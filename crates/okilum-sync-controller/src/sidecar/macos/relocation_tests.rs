use super::*;
use crate::sidecar::Intent;
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};
use uuid::Uuid;

type Hook = Box<dyn FnMut(&UnixStore)>;

struct Fake {
    store: UnixStore,
    helper: String,
    status: Status,
    running: bool,
    /// The running app's bundle does not satisfy the signing policy.
    foreign_signature: bool,
    register_fails: bool,
    /// After registration launchd needs user approval.
    approval: bool,
    on_verify: Option<Hook>,
    calls: Vec<&'static str>,
}
impl Fake {
    fn new(store: &UnixStore, helper: &str) -> Self {
        Self {
            store: store.clone(),
            helper: helper.into(),
            status: Status::Enabled,
            running: false,
            foreign_signature: false,
            register_fails: false,
            approval: false,
            on_verify: None,
            calls: Vec::new(),
        }
    }
}
impl Port for Fake {
    fn verify(&mut self, binding: &Binding) -> Result<()> {
        self.calls.push("verify");
        // The production guard verifies only the running bundle's own helper.
        ensure!(
            binding.supervisor == self.helper,
            "binding names another bundle"
        );
        ensure!(!self.foreign_signature, "code requirement not satisfied");
        if let Some(hook) = &mut self.on_verify {
            hook(&self.store);
        }
        Ok(())
    }
    fn helper_running(&mut self) -> Result<bool> {
        self.calls.push("running");
        Ok(self.running)
    }
    fn status(&mut self) -> Result<Status> {
        self.calls.push("status");
        Ok(self.status)
    }
    fn unregister(&mut self) -> Result<()> {
        self.calls.push("unregister");
        ensure!(!self.running, "unregister of a running helper");
        self.status = Status::NotRegistered;
        Ok(())
    }
    fn register(&mut self, _: Instant) -> Result<()> {
        self.calls.push("register");
        ensure!(
            !self.register_fails,
            "ServiceManagement registration failed"
        );
        self.status = if self.approval {
            Status::RequiresApproval
        } else {
            Status::Enabled
        };
        Ok(())
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    store: UnixStore,
    binding: Binding,
    /// This app's helper after the move.
    helper: String,
}

/// An account journal bound to `<root>/Applications/Okilum.app`, now moved to
/// `<root>/home/Applications/Okilum.app`. `claimed` completes the launch.
fn enrolled(claimed: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state = root.join("Sync");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let store = UnixStore::open_existing(&state).unwrap();
    let old = root.join("Applications/Okilum.app/Contents/MacOS/okilum-sync-supervisor");
    let helper = root.join("home/Applications/Okilum.app/Contents/MacOS/okilum-sync-supervisor");
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    fs::write(&helper, b"helper").unwrap();
    let binding = Binding {
        installation: Uuid::new_v4(),
        instance: Uuid::new_v4(),
        owner: "501".into(),
        supervisor: old.to_str().unwrap().into(),
        state_directory: state.to_str().unwrap().into(),
        device_identity: "retained-device".into(),
    };
    store
        .begin(soon())
        .unwrap()
        .commit(Envelope::first_with_launch(binding.clone()))
        .unwrap();
    if claimed {
        store
            .dispatch_launch(&binding, soon())
            .unwrap()
            .execute(|_| Ok(()))
            .unwrap();
        store.claim_launch(&binding, soon()).unwrap();
    }
    Fixture {
        _dir: dir,
        root,
        state,
        store,
        binding,
        helper: helper.to_str().unwrap().into(),
    }
}
fn saved(store: &UnixStore) -> Envelope {
    store
        .begin(soon())
        .unwrap()
        .current()
        .unwrap()
        .unwrap()
        .clone()
}

#[test]
fn a_moved_app_rebinds_only_the_helper_path_and_registers_its_own_agent() {
    let f = enrolled(true);
    let before = saved(&f.store);
    let mut port = Fake::new(&f.store, &f.helper);
    let outcome = relocate(&f.state, &f.helper, &mut port, soon()).unwrap();
    assert_eq!(
        outcome,
        Outcome::Relocated {
            from: f.binding.supervisor.clone(),
            approval_required: false
        }
    );
    // No Stop, no effect before the new bundle is verified; the old agent is
    // unregistered only while no helper runs, then this bundle registers.
    assert_eq!(
        port.calls,
        [
            "running",
            "verify",
            "running",
            "verify",
            "status",
            "unregister",
            "status",
            "verify",
            "register",
            "status"
        ]
    );
    let after = saved(&f.store);
    let mut expected = f.binding.clone();
    expected.supervisor = f.helper.clone();
    assert_eq!(after.binding(), &expected);
    assert_eq!(after.revision(), before.revision() + 1);
    assert_eq!(after.intent(), Intent::Enabled);
    assert_eq!(after.journal_epoch(), before.journal_epoch());
    // The claimed generation is kept; the relocated helper re-claims it.
    assert_eq!(after.launch_registration(), before.launch_registration());
    assert!(!f.state.join(MARKER).exists());
    // Relocated once: the next launch has nothing to do.
    let mut again = Fake::new(&f.store, &f.helper);
    assert_eq!(
        relocate(&f.state, &f.helper, &mut again, soon()).unwrap(),
        Outcome::NotNeeded
    );
    assert!(again.calls.is_empty());
    assert_eq!(saved(&f.store), after);
}

#[test]
fn an_unregistered_agent_is_registered_and_approval_is_reported() {
    let f = enrolled(true);
    let mut port = Fake::new(&f.store, &f.helper);
    port.status = Status::NotFound;
    port.approval = true;
    let outcome = relocate(&f.state, &f.helper, &mut port, soon()).unwrap();
    assert_eq!(
        outcome,
        Outcome::Relocated {
            from: f.binding.supervisor.clone(),
            approval_required: true
        }
    );
    assert!(!port.calls.contains(&"unregister"));
}

#[test]
fn an_existing_copy_at_the_bound_path_is_never_adopted() {
    let f = enrolled(true);
    fs::create_dir_all(Path::new(&f.binding.supervisor).parent().unwrap()).unwrap();
    fs::write(&f.binding.supervisor, b"other copy").unwrap();
    let before = saved(&f.store);
    let mut port = Fake::new(&f.store, &f.helper);
    assert_eq!(
        relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
        Outcome::OtherCopy(f.binding.supervisor.clone())
    );
    assert!(port.calls.is_empty());
    assert_eq!(saved(&f.store), before);
}

#[test]
fn a_running_helper_a_foreign_signature_or_an_unsettled_journal_change_nothing() {
    type Setup = fn(&mut Fake);
    let refusals: [(&str, Setup); 2] = [
        ("running", |port| port.running = true),
        ("signature", |port| port.foreign_signature = true),
    ];
    for (name, setup) in refusals {
        let f = enrolled(true);
        let before = saved(&f.store);
        let mut port = Fake::new(&f.store, &f.helper);
        setup(&mut port);
        assert!(
            relocate(&f.state, &f.helper, &mut port, soon()).is_err(),
            "{name}"
        );
        assert_eq!(saved(&f.store), before, "{name}");
        assert!(!f.state.join(MARKER).exists(), "{name}");
        assert!(
            !port.calls.contains(&"unregister") && !port.calls.contains(&"register"),
            "{name}: {:?}",
            port.calls
        );
    }
    // Not yet launched, or disabled: no claimed helper to move.
    let ready = enrolled(false);
    let disabled = enrolled(true);
    let current = saved(&disabled.store);
    disabled
        .store
        .begin(soon())
        .unwrap()
        .commit(current.set_intent(Intent::Disabled).unwrap())
        .unwrap();
    for f in [ready, disabled] {
        let before = saved(&f.store);
        let mut port = Fake::new(&f.store, &f.helper);
        assert!(relocate(&f.state, &f.helper, &mut port, soon()).is_err());
        assert!(port.calls.is_empty());
        assert_eq!(saved(&f.store), before);
    }
}

#[test]
fn a_journal_change_during_verification_wins_over_the_relocation() {
    let f = enrolled(true);
    let mut port = Fake::new(&f.store, &f.helper);
    port.on_verify = Some(Box::new(|store: &UnixStore| {
        let mut tx = store.begin(soon()).unwrap();
        let current = tx.current().unwrap().unwrap().clone();
        tx.commit(current.set_intent(Intent::Disabled).unwrap())
            .unwrap();
    }));
    assert!(relocate(&f.state, &f.helper, &mut port, soon()).is_err());
    let after = saved(&f.store);
    assert_eq!(after.intent(), Intent::Disabled);
    assert_eq!(after.binding(), &f.binding);
    assert!(!f.state.join(MARKER).exists());
    assert!(!port.calls.contains(&"register"));
}

#[test]
fn an_interrupted_registration_is_finished_by_the_next_launch_without_a_second_rebind() {
    let f = enrolled(true);
    let before = saved(&f.store);
    let mut failing = Fake::new(&f.store, &f.helper);
    failing.register_fails = true;
    assert!(relocate(&f.state, &f.helper, &mut failing, soon()).is_err());
    let rebound = saved(&f.store);
    assert_eq!(rebound.binding().supervisor, f.helper);
    assert!(f.state.join(MARKER).exists(), "marker kept for the retry");
    // The previous registration is already gone: register only.
    let mut port = Fake::new(&f.store, &f.helper);
    port.status = Status::NotRegistered;
    assert_eq!(
        relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
        Outcome::Relocated {
            from: f.binding.supervisor.clone(),
            approval_required: false
        }
    );
    assert_eq!(
        port.calls,
        ["running", "status", "verify", "register", "status"]
    );
    assert_eq!(saved(&f.store), rebound);
    assert_eq!(rebound.revision(), before.revision() + 1);
    assert!(!f.state.join(MARKER).exists());
}

#[test]
fn a_helper_already_started_by_the_new_registration_settles_the_marker() {
    let f = enrolled(true);
    let mut failing = Fake::new(&f.store, &f.helper);
    failing.register_fails = true;
    assert!(relocate(&f.state, &f.helper, &mut failing, soon()).is_err());
    let mut port = Fake::new(&f.store, &f.helper);
    port.running = true;
    assert!(matches!(
        relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
        Outcome::Relocated { .. }
    ));
    assert_eq!(port.calls, ["running"]);
    assert!(!f.state.join(MARKER).exists());
}

#[test]
fn a_marker_of_another_bundle_or_without_a_journal_is_dropped_without_effects() {
    let f = enrolled(true);
    let mut port = Fake::new(&f.store, &f.helper);
    relocate(&f.state, &f.helper, &mut port, soon()).unwrap();
    let after = saved(&f.store);
    let foreign = Marker {
        from: "/elsewhere/helper".into(),
        to: "/another/helper".into(),
        journal_epoch: after.journal_epoch(),
        phase: Phase::Unregistered,
    };
    private::write(
        &f.state.join(MARKER),
        &serde_json::to_vec(&foreign).unwrap(),
    )
    .unwrap();
    let mut port = Fake::new(&f.store, &f.helper);
    assert_eq!(
        relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
        Outcome::NotNeeded
    );
    assert!(port.calls.is_empty());
    assert!(!f.state.join(MARKER).exists());
    assert_eq!(saved(&f.store), after);
    // This bundle's marker from another journal epoch is not inherited either.
    let stale = Marker {
        to: f.helper.clone(),
        journal_epoch: Uuid::new_v4(),
        ..foreign
    };
    private::write(&f.state.join(MARKER), &serde_json::to_vec(&stale).unwrap()).unwrap();
    let mut port = Fake::new(&f.store, &f.helper);
    port.status = Status::NotRegistered;
    assert_eq!(
        relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
        Outcome::NotNeeded
    );
    assert!(port.calls.is_empty());
    assert!(!f.state.join(MARKER).exists());
    // A missing state folder: nothing to relocate, nothing created.
    let missing = f.root.join("missing");
    let mut port = Fake::new(&f.store, &f.helper);
    assert_eq!(
        relocate(&missing, &f.helper, &mut port, soon()).unwrap(),
        Outcome::NotNeeded
    );
    assert!(!missing.exists());
}

#[test]
fn only_the_system_or_account_applications_folder_is_an_install_location() {
    let home = Path::new("/Users/someone");
    for allowed in [
        "/Applications/Okilum.app",
        "/Users/someone/Applications/Okilum.app",
    ] {
        assert!(
            install_location_allowed(Path::new(allowed), home),
            "{allowed}"
        );
    }
    for refused in [
        "/Users/someone/Downloads/Okilum.app",
        "/private/var/folders/xy/T/AppTranslocation/1234/d/Okilum.app",
        "/Volumes/Okilum/Okilum.app",
        "/Applications/Tools/Okilum.app",
        "/Users/other/Applications/Okilum.app",
        "/Users/someone/Applications/Okilum",
    ] {
        assert!(
            !install_location_allowed(Path::new(refused), home),
            "{refused}"
        );
    }
}

/// The registration persisted but the marker removal was lost: the retry
/// sees this bundle's own record and never unregisters it.
#[test]
fn a_retry_after_a_persisted_registration_never_removes_it() {
    for (status, approval) in [(Status::Enabled, false), (Status::RequiresApproval, true)] {
        let f = enrolled(true);
        let mut failing = Fake::new(&f.store, &f.helper);
        failing.register_fails = true;
        assert!(relocate(&f.state, &f.helper, &mut failing, soon()).is_err());
        let mut port = Fake::new(&f.store, &f.helper);
        port.status = status;
        assert_eq!(
            relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
            Outcome::Relocated {
                from: f.binding.supervisor.clone(),
                approval_required: approval
            }
        );
        assert_eq!(port.calls, ["running", "status"], "{status:?}");
        assert!(!f.state.join(MARKER).exists());
    }
}

/// Rebound but the previous registration not yet confirmed gone (crash right
/// after the journal revision): a running helper is not taken for ours.
#[test]
fn a_running_helper_before_the_old_registration_is_removed_is_not_taken_for_ours() {
    let f = enrolled(true);
    let saved_before = saved(&f.store);
    let rebound = saved_before.relocate_supervisor(f.helper.clone()).unwrap();
    let marker = Marker {
        from: f.binding.supervisor.clone(),
        to: f.helper.clone(),
        journal_epoch: rebound.journal_epoch(),
        phase: Phase::Rebound,
    };
    private::write(&f.state.join(MARKER), &serde_json::to_vec(&marker).unwrap()).unwrap();
    f.store.begin(soon()).unwrap().commit(rebound).unwrap();
    let mut port = Fake::new(&f.store, &f.helper);
    port.running = true;
    assert!(relocate(&f.state, &f.helper, &mut port, soon()).is_err());
    assert_eq!(port.calls, ["running"]);
    assert!(f.state.join(MARKER).exists());
    // Once it exited, the stale registration is replaced as usual.
    let mut port = Fake::new(&f.store, &f.helper);
    assert!(matches!(
        relocate(&f.state, &f.helper, &mut port, soon()).unwrap(),
        Outcome::Relocated { .. }
    ));
    assert!(port.calls.contains(&"unregister"));
}
