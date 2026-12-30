use super::*;
use crate::sidecar::{authority::Envelope, store::UnixStore, supervisor::ipc::Scope, Intent};
use std::{
    cell::{Cell, RefCell},
    fs,
    os::unix::fs::PermissionsExt,
    rc::Rc,
};
use uuid::Uuid;

struct Proof {
    store: UnixStore,
    refuse: Rc<Cell<bool>>,
    live: Rc<RefCell<Option<Scope>>>,
    checks: Cell<usize>,
    observations: Cell<usize>,
    refuse_after_first: bool,
}
impl RegistrationProof for Proof {
    fn verify(&self, _: &Binding, deadline: Instant) -> Result<()> {
        // Native payload verification also reads selection using this store.
        // Every boundary must permit a fresh lock: no nested coordinator lock.
        let _tx = self.store.begin(deadline)?;
        self.checks.set(self.checks.get() + 1);
        ensure!(
            !(self.refuse.get() || self.refuse_after_first && self.checks.get() > 1),
            "fixture bundle/payload verification refused"
        );
        Ok(())
    }
    fn observe(&self, _: &Binding, deadline: Instant) -> Result<Discovered> {
        self.observations.set(self.observations.get() + 1);
        let _tx = self.store.begin(deadline)?;
        Ok(match self.live.borrow().clone() {
            Some(scope) => Discovered::Live(scope),
            None => Discovered::Unreachable("fixture peer unavailable or signature refused".into()),
        })
    }
}
struct Service {
    store: UnixStore,
    binding: Binding,
    calls: Rc<Cell<usize>>,
    status: Rc<Cell<Status>>,
    status_error: Rc<Cell<bool>>,
    helper_running: Rc<Cell<Option<bool>>>,
    helper_running_after_first: Rc<Cell<Option<bool>>>,
    helper_checks: Rc<Cell<usize>>,
    change_on_second_status: Rc<Cell<bool>>,
    status_calls: Cell<usize>,
    before_register: Option<Box<dyn FnMut()>>,
    fail_register: Rc<Cell<bool>>,
    registered_status: Status,
    claim: Rc<Cell<bool>>,
    live: Rc<RefCell<Option<Scope>>>,
}
impl RegistrationPort for Service {
    fn status(&mut self, deadline: Instant) -> Result<Status> {
        let _tx = self.store.begin(deadline)?;
        ensure!(
            !self.status_error.get(),
            "fixture native status unavailable"
        );
        self.status_calls.set(self.status_calls.get() + 1);
        if self.change_on_second_status.get() && self.status_calls.get() == 2 {
            self.status.set(Status::Enabled);
        }
        Ok(self.status.get())
    }
    fn helper_running(&mut self, deadline: Instant) -> Result<bool> {
        let _tx = self.store.begin(deadline)?;
        let count = self.helper_checks.get() + 1;
        self.helper_checks.set(count);
        let state = if count > 1 && self.helper_running_after_first.get().is_some() {
            self.helper_running_after_first.get()
        } else {
            self.helper_running.get()
        };
        state.context("fixture helper state uncertain")
    }
    fn register(&mut self, deadline: Instant) -> Result<()> {
        if let Some(other) = &mut self.before_register {
            other();
        }
        self.calls.set(self.calls.get() + 1);
        ensure!(!self.fail_register.get(), "fixture registration failed");
        self.status.set(self.registered_status);
        if self.claim.get() {
            // Simulate launchd's helper claiming immediately during register.
            // This is the positive control for release-before-native-effect.
            let generation = self.store.claim_launch(&self.binding, deadline)?;
            *self.live.borrow_mut() = Some(Scope {
                installation: self.binding.installation,
                instance: self.binding.instance,
                generation,
            });
        } else {
            let _tx = self.store.begin(deadline)?;
        }
        Ok(())
    }
}
type Guard = RegistrationGuard<crate::sidecar::store::UnixDir, Proof, Service>;
struct World {
    _root: tempfile::TempDir,
    store: UnixStore,
    binding: Binding,
    calls: Rc<Cell<usize>>,
    status: Rc<Cell<Status>>,
    status_error: Rc<Cell<bool>>,
    helper_running: Rc<Cell<Option<bool>>>,
    helper_running_after_first: Rc<Cell<Option<bool>>>,
    helper_checks: Rc<Cell<usize>>,
    refuse: Rc<Cell<bool>>,
    change: Rc<Cell<bool>>,
    fail: Rc<Cell<bool>>,
    claim: Rc<Cell<bool>>,
    live: Rc<RefCell<Option<Scope>>>,
}
fn soon() -> Instant {
    Instant::now() + Duration::from_secs(2)
}
impl World {
    fn new(ready: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let store = UnixStore::open_existing(root.path()).unwrap();
        let binding = Binding {
            installation: Uuid::new_v4(),
            instance: Uuid::new_v4(),
            owner: rustix::process::geteuid().as_raw().to_string(),
            supervisor: "/fixture/helper".into(),
            state_directory: root.path().to_str().unwrap().into(),
            device_identity: "fixture-device".into(),
        };
        let first = if ready {
            Envelope::first_with_launch(binding.clone())
        } else {
            Envelope::first(binding.clone())
        };
        store.begin(soon()).unwrap().commit(first).unwrap();
        Self {
            _root: root,
            store,
            binding,
            calls: Rc::new(Cell::new(0)),
            status: Rc::new(Cell::new(Status::NotRegistered)),
            status_error: Rc::new(Cell::new(false)),
            helper_running: Rc::new(Cell::new(Some(false))),
            helper_running_after_first: Rc::new(Cell::new(None)),
            helper_checks: Rc::new(Cell::new(0)),
            refuse: Rc::new(Cell::new(false)),
            change: Rc::new(Cell::new(false)),
            fail: Rc::new(Cell::new(false)),
            claim: Rc::new(Cell::new(false)),
            live: Rc::new(RefCell::new(None)),
        }
    }
    fn guard(&self) -> Guard {
        let proof = Proof {
            store: self.store.clone(),
            refuse: self.refuse.clone(),
            live: self.live.clone(),
            checks: Cell::new(0),
            observations: Cell::new(0),
            refuse_after_first: false,
        };
        let service = Service {
            store: self.store.clone(),
            binding: self.binding.clone(),
            calls: self.calls.clone(),
            status: self.status.clone(),
            status_error: self.status_error.clone(),
            helper_running: self.helper_running.clone(),
            helper_running_after_first: self.helper_running_after_first.clone(),
            helper_checks: self.helper_checks.clone(),
            status_calls: Cell::new(0),
            before_register: None,
            change_on_second_status: self.change.clone(),
            fail_register: self.fail.clone(),
            registered_status: Status::Enabled,
            claim: self.claim.clone(),
            live: self.live.clone(),
        };
        Guard::new(
            self.binding.clone(),
            self.store.clone(),
            proof,
            service,
            Duration::from_secs(2),
        )
        .unwrap()
    }
}
#[test]
fn native_boundaries_release_the_journal_and_one_helper_can_claim() {
    let world = World::new(true);
    world.claim.set(true);
    let mut guard = world.guard();
    assert_eq!(guard.register_prepared().unwrap(), ManagedStatus::Running);
    assert_eq!(world.calls.get(), 1);
    assert_eq!(guard.register_prepared().unwrap(), ManagedStatus::Running);
    assert_eq!(
        world.calls.get(),
        1,
        "existing signed generation was registered twice"
    );
    assert!(world.store.claim_launch(&world.binding, soon()).is_err());
}
#[test]
fn registration_without_live_signed_generation_never_grants_second_dispatch() {
    let world = World::new(true);
    let mut guard = world.guard();
    assert_eq!(
        guard.register_prepared().unwrap(),
        ManagedStatus::RecoveryPending
    );
    assert_eq!(
        guard.register_prepared().unwrap(),
        ManagedStatus::RecoveryPending
    );
    assert_eq!(world.calls.get(), 1);
    // Even if ServiceManagement later forgets the registration, the intent is spent.
    world.status.set(Status::NotRegistered);
    assert!(guard.register_prepared().is_err());
    assert_eq!(world.calls.get(), 1);
}
#[test]
fn existing_registration_in_every_native_state_is_inert_without_live_peer() {
    for status in [Status::Enabled, Status::RequiresApproval] {
        let world = World::new(true);
        world.status.set(status);
        assert_eq!(
            world.guard().register_prepared().unwrap(),
            ManagedStatus::RecoveryPending
        );
        assert_eq!(world.calls.get(), 0);
        let tx = world.store.begin(soon()).unwrap();
        assert_eq!(
            tx.current().unwrap().unwrap().revision(),
            1,
            "observation consumed an intent"
        );
    }
}
#[test]
fn failed_native_registration_and_changed_status_consume_dispatch_without_retry() {
    for changed in [false, true] {
        let world = World::new(true);
        world.fail.set(!changed);
        world.change.set(changed);
        let mut guard = world.guard();
        assert!(guard.register_prepared().is_err());
        world.status.set(Status::NotRegistered);
        assert!(world.guard().register_prepared().is_err());
        assert_eq!(world.calls.get(), usize::from(!changed));
        assert_eq!(world.guard().status(), ManagedStatus::RecoveryPending);
    }
}
#[test]
fn missing_legacy_corrupt_disabled_or_changed_binding_has_no_native_effect() {
    for damage in 0..5 {
        let world = World::new(damage != 0);
        match damage {
            0 => {} // Existing journal has no launch generation.
            1 => {
                fs::remove_file(world._root.path().join("sidecar.json")).unwrap();
            }
            2 => {
                fs::write(world._root.path().join("sidecar.json"), b"{").unwrap();
            }
            3 => {
                let mut tx = world.store.begin(soon()).unwrap();
                let saved = tx.current().unwrap().unwrap().clone();
                tx.commit(saved.set_intent(Intent::Disabled).unwrap())
                    .unwrap();
            }
            _ => {}
        }
        let mut guard = world.guard();
        if damage == 4 {
            guard.binding.instance = Uuid::new_v4();
        }
        assert!(guard.register_prepared().is_err());
        assert_eq!(world.calls.get(), 0);
        assert_eq!(guard.status(), ManagedStatus::RecoveryPending);
    }
}
#[test]
fn outer_transaction_is_refused_with_no_native_effect_and_verification_failure_is_inert() {
    let world = World::new(true);
    let held = world.store.begin(soon()).unwrap();
    let mut bounded = world.guard();
    bounded.budget = Duration::from_millis(30);
    assert!(bounded.register_prepared().is_err());
    assert_eq!(world.calls.get(), 0);
    drop(held);
    world.refuse.set(true);
    assert!(world.guard().register_prepared().is_err());
    assert_eq!(world.calls.get(), 0);
    world.refuse.set(false);
    world.claim.set(true);
    assert_eq!(
        world.guard().register_prepared().unwrap(),
        ManagedStatus::Running
    );
}

#[test]
fn a_competing_guard_during_the_native_call_cannot_dispatch_again() {
    let world = World::new(true);
    let mut first = world.guard();
    let mut competing = world.guard();
    let attempted = Rc::new(Cell::new(false));
    let control = attempted.clone();
    first.service.before_register = Some(Box::new(move || {
        // ServiceManagement still says NotRegistered at this exact boundary.
        // The journal lock is free, but its dispatch is already consumed.
        assert!(competing.register_prepared().is_err());
        control.set(true);
    }));
    assert_eq!(
        first.register_prepared().unwrap(),
        ManagedStatus::RecoveryPending
    );
    assert!(attempted.get(), "competing attempt was not exercised");
    assert_eq!(world.calls.get(), 1);
}

#[test]
fn payload_or_bundle_change_after_dispatch_consumes_permission_without_native_call() {
    let world = World::new(true);
    let mut guard = world.guard();
    guard.proof.refuse_after_first = true;
    assert!(guard.register_prepared().is_err());
    assert_eq!(world.calls.get(), 0);
    assert!(world.guard().register_prepared().is_err());
    assert_eq!(world.calls.get(), 0);
}

fn generation(world: &World) -> Uuid {
    world
        .store
        .begin(soon())
        .unwrap()
        .current()
        .unwrap()
        .unwrap()
        .launch_registration()
        .unwrap()
        .generation()
}

#[test]
fn confirmed_enable_consumes_only_the_displayed_generation() {
    let world = World::new(true);
    let confirmed = generation(&world);
    let mut guard = world.guard();
    assert!(guard.enable_confirmed(Uuid::new_v4()).is_err());
    assert_eq!(world.calls.get(), 0);
    assert_eq!(
        world
            .store
            .begin(soon())
            .unwrap()
            .current()
            .unwrap()
            .unwrap()
            .revision(),
        1
    );
    // Positive control: rejecting a stale click did not spend the valid intent.
    world.claim.set(true);
    assert_eq!(
        guard.enable_confirmed(confirmed).unwrap(),
        ManagedStatus::Running
    );
    assert_eq!(world.calls.get(), 1);
    assert_eq!(
        guard.enable_confirmed(confirmed).unwrap(),
        ManagedStatus::Running
    );
    assert_eq!(world.calls.get(), 1);
}

#[test]
fn pending_approval_never_waits_for_a_peer_or_repeats_registration() {
    let world = World::new(true);
    let confirmed = generation(&world);
    let mut guard = world.guard();
    guard.service.registered_status = Status::RequiresApproval;
    assert_eq!(guard.status(), ManagedStatus::RecoveryPending);
    assert_eq!(
        guard.proof.observations.get(),
        0,
        "Ready has no peer to await"
    );

    // Native registration succeeds, but launchd cannot start the helper until
    // the user approves. Keep the one durable dispatch, without polling a peer.
    assert_eq!(
        guard.enable_confirmed(confirmed).unwrap(),
        ManagedStatus::RecoveryPending
    );
    assert_eq!(world.status.get(), Status::RequiresApproval);
    let pending = world
        .store
        .begin(soon())
        .unwrap()
        .current()
        .unwrap()
        .unwrap()
        .clone();
    assert_eq!(
        pending.launch_registration().unwrap().phase(),
        Phase::Dispatched
    );
    for _ in 0..3 {
        assert_eq!(guard.status(), ManagedStatus::RecoveryPending);
        assert_eq!(
            guard.enable_confirmed(confirmed).unwrap(),
            ManagedStatus::RecoveryPending
        );
    }
    assert_eq!(guard.proof.observations.get(), 0);
    assert_eq!(world.calls.get(), 1);
    assert_eq!(
        world.store.begin(soon()).unwrap().current().unwrap(),
        Some(&pending)
    );

    // A fresh coordinator (e.g. after reopening the window) is equally inert.
    let mut reopened = world.guard();
    assert_eq!(
        reopened.register_prepared().unwrap(),
        ManagedStatus::RecoveryPending
    );
    assert_eq!(reopened.proof.observations.get(), 0);
    assert_eq!(world.calls.get(), 1);

    // Positive control: approval lets the existing helper claim the SAME
    // generation. A subsequent explicit status check must observe it normally.
    world.status.set(Status::Enabled);
    let claimed = world.store.claim_launch(&world.binding, soon()).unwrap();
    assert_eq!(claimed, confirmed);
    *world.live.borrow_mut() = Some(Scope {
        installation: world.binding.installation,
        instance: world.binding.instance,
        generation: claimed,
    });
    assert_eq!(reopened.status(), ManagedStatus::Running);
    assert_eq!(reopened.proof.observations.get(), 1);
    assert_eq!(
        reopened.register_prepared().unwrap(),
        ManagedStatus::Running
    );
    assert_eq!(world.calls.get(), 1);
    // Claimed does not substitute for an authenticated, responding peer.
    *world.live.borrow_mut() = None;
    assert_eq!(reopened.status(), ManagedStatus::RecoveryPending);
    assert_eq!(reopened.proof.observations.get(), 3);
}

#[test]
fn confirmed_enable_cannot_rearm_after_native_failure_or_lost_peer() {
    for fail in [false, true] {
        let world = World::new(true);
        let confirmed = generation(&world);
        world.fail.set(fail);
        let result = world.guard().enable_confirmed(confirmed);
        if fail {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), ManagedStatus::RecoveryPending);
        }
        world.status.set(Status::NotRegistered);
        world.fail.set(false);
        assert!(world.guard().enable_confirmed(confirmed).is_err());
        assert_eq!(world.calls.get(), 1);
    }
}

#[test]
fn a_competing_confirmed_click_cannot_create_a_second_daemon() {
    let world = World::new(true);
    let confirmed = generation(&world);
    let mut first = world.guard();
    let mut second = world.guard();
    let exercised = Rc::new(Cell::new(false));
    let witness = exercised.clone();
    first.service.before_register = Some(Box::new(move || {
        assert!(second.enable_confirmed(confirmed).is_err());
        witness.set(true);
    }));
    world.claim.set(true);
    assert_eq!(
        first.enable_confirmed(confirmed).unwrap(),
        ManagedStatus::Running
    );
    assert!(exercised.get());
    assert_eq!(world.calls.get(), 1);
}
#[test]
fn never_registered_agent_reported_not_found_registers_once() {
    // #2589: BTM "record not found" before the first registration on macOS 15.
    let world = World::new(true);
    world.status.set(Status::NotFound);
    let _ = world.guard().register_prepared();
    assert_eq!(
        world.calls.get(),
        1,
        "NotFound must permit the one registration"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod issue3313 {
    use super::*;
    use crate::{
        daemon::DaemonIdentity,
        sidecar::macos::connect::{
            complete_explicit_connect, ConnectBudget, ConnectOutcome, ConnectRegistration, Readback,
        },
    };

    struct ConnectAdapter<'a> {
        guard: Guard,
        on_wait: Option<Box<dyn FnMut() + 'a>>,
    }
    impl ConnectRegistration for ConnectAdapter<'_> {
        fn register_prepared(&mut self) -> Result<ManagedStatus> {
            self.guard.register_or_retry_prepared()
        }
        fn native_status(&mut self) -> Result<Status> {
            self.guard.native_status()
        }
        fn managed_status(&mut self, deadline: Instant) -> ManagedStatus {
            self.guard.status_until(deadline)
        }
        fn wait(&mut self) {
            if let Some(cb) = &mut self.on_wait {
                cb();
            }
        }
    }

    fn fixture_identity(world: &World) -> DaemonIdentity {
        DaemonIdentity {
            config_file: world._root.path().join("config.xml"),
            device_id: world.binding.device_identity.clone(),
            certificate_hash: "fixture-certificate".into(),
        }
    }

    /// (a) Interrupted first Connect left `Phase::Dispatched` without a native
    /// record (either crash before `register` or failed `register`). With both
    /// the native record (`NotRegistered` / `NotFound`) and helper verified
    /// absent, a new Connect retries with the exact same identity and
    /// generation and reaches `Ready`.
    #[test]
    fn dispatched_with_absent_record_and_helper_retries_same_identity() -> Result<()> {
        for (absent_status, register_failed_first) in [
            (Status::NotRegistered, false),
            (Status::NotFound, false),
            (Status::NotRegistered, true),
        ] {
            let world = World::new(true);
            let original_gen = generation(&world);
            let original_epoch = world
                .store
                .begin(soon())?
                .current()?
                .unwrap()
                .journal_epoch();
            let original_binding = world.binding.clone();

            if register_failed_first {
                world.status.set(absent_status);
                world.fail.set(true);
                assert!(world.guard().register_or_retry_prepared().is_err());
                assert_eq!(world.calls.get(), 1);
                world.fail.set(false);
            } else {
                // Crash right after the Dispatched journal commit, before native register.
                let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
                assert_eq!(world.calls.get(), 0);
            }
            assert_eq!(
                world
                    .store
                    .begin(soon())?
                    .current()?
                    .unwrap()
                    .launch_registration()
                    .unwrap()
                    .phase(),
                Phase::Dispatched
            );

            // Retry Connect: native record is absent and helper is confirmed absent.
            world.status.set(absent_status);
            world.helper_running.set(Some(false));
            world.claim.set(true);
            let expected_calls = world.calls.get() + 1;
            let mut adapter = ConnectAdapter {
                guard: world.guard(),
                on_wait: None,
            };
            let identity = fixture_identity(&world);
            let budget = ConnectBudget::new(Duration::from_secs(2), Duration::from_secs(2))?;
            let outcome =
                complete_explicit_connect(&mut adapter, identity.clone(), budget, |_, _| {
                    Ok(Readback::Verified)
                })?;
            let ConnectOutcome::Ready {
                config_path,
                device_id,
            } = outcome
            else {
                panic!("retried Connect must reach Ready");
            };
            assert_eq!(config_path, identity.config_file);
            assert_eq!(device_id, original_binding.device_identity);
            assert_eq!(world.calls.get(), expected_calls);
            assert!(
                world.helper_checks.get() >= 1,
                "retry must verify helper absence"
            );

            let final_envelope = world.store.begin(soon())?.current()?.unwrap().clone();
            assert_eq!(final_envelope.binding(), &original_binding);
            assert_eq!(final_envelope.journal_epoch(), original_epoch);
            let launch = final_envelope.launch_registration().unwrap();
            assert_eq!(launch.generation(), original_gen);
            assert_eq!(launch.phase(), Phase::Claimed);
        }
        Ok(())
    }

    /// (b) `Dispatched` journal with an existing native record never duplicates
    /// registration: `RequiresApproval` surfaces the expected system action,
    /// and `Enabled` continues observing until the helper claims and answers.
    #[test]
    fn dispatched_with_existing_native_record_observes_or_shows_approval_without_duplicating(
    ) -> Result<()> {
        // Case 1: RequiresApproval -> surfaces ConnectOutcome::RequiresApproval without registering.
        let world = World::new(true);
        let original_gen = generation(&world);
        let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
        let rev_before = world.store.begin(soon())?.current()?.unwrap().revision();
        world.status.set(Status::RequiresApproval);
        let mut adapter = ConnectAdapter {
            guard: world.guard(),
            on_wait: None,
        };
        let identity = fixture_identity(&world);
        let budget = ConnectBudget::new(Duration::from_secs(2), Duration::from_secs(2))?;
        let outcome = complete_explicit_connect(&mut adapter, identity.clone(), budget, |_, _| {
            panic!("approval-pending Connect must not reach REST")
        })?;
        assert!(matches!(
            outcome,
            ConnectOutcome::RequiresApproval {
                config_path,
                device_id
            } if config_path == identity.config_file && device_id == identity.device_id
        ));
        assert_eq!(world.calls.get(), 0, "must not duplicate native register");
        assert_eq!(generation(&world), original_gen);
        assert_eq!(
            world.store.begin(soon())?.current()?.unwrap().revision(),
            rev_before
        );

        // Case 2: Enabled -> continues observing until helper claims the same generation.
        let world = World::new(true);
        let original_gen = generation(&world);
        let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
        world.status.set(Status::Enabled);
        let store = world.store.clone();
        let binding = world.binding.clone();
        let live = world.live.clone();
        let mut claimed_once = false;
        let mut adapter = ConnectAdapter {
            guard: world.guard(),
            on_wait: Some(Box::new(move || {
                if !claimed_once {
                    claimed_once = true;
                    let claimed = store.claim_launch(&binding, soon()).unwrap();
                    assert_eq!(claimed, original_gen);
                    *live.borrow_mut() = Some(Scope {
                        installation: binding.installation,
                        instance: binding.instance,
                        generation: claimed,
                    });
                }
            })),
        };
        let identity = fixture_identity(&world);
        let outcome = complete_explicit_connect(&mut adapter, identity.clone(), budget, |_, _| {
            Ok(Readback::Verified)
        })?;
        assert!(matches!(
            outcome,
            ConnectOutcome::Ready {
                config_path,
                device_id
            } if config_path == identity.config_file && device_id == identity.device_id
        ));
        assert_eq!(world.calls.get(), 0, "must not duplicate native register");
        assert_eq!(generation(&world), original_gen);
        Ok(())
    }

    /// (c) Fail-closed negative controls: whenever native record status or
    /// helper absence cannot be confirmed, Connect refuses to retry and makes
    /// zero native register calls.
    #[test]
    fn dispatched_retry_fails_closed_when_absence_cannot_be_confirmed() -> Result<()> {
        // 1. Helper is running despite NotRegistered.
        {
            let world = World::new(true);
            let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
            world.status.set(Status::NotRegistered);
            world.helper_running.set(Some(true));
            assert!(world.guard().register_or_retry_prepared().is_err());
            assert_eq!(world.calls.get(), 0);
        }
        // 2. Helper state check errors (uncertain).
        {
            let world = World::new(true);
            let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
            world.status.set(Status::NotRegistered);
            world.helper_running.set(None);
            assert!(world.guard().register_or_retry_prepared().is_err());
            assert_eq!(world.calls.get(), 0);
        }
        // 3. Native status query errors (uncertain).
        {
            let world = World::new(true);
            let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
            world.status_error.set(true);
            assert!(world.guard().register_or_retry_prepared().is_err());
            assert_eq!(world.calls.get(), 0);
        }
        // 4. Helper appears between pre-dispatch check and register call.
        {
            let world = World::new(true);
            let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
            world.status.set(Status::NotRegistered);
            world.helper_running.set(Some(false));
            world.helper_running_after_first.set(Some(true));
            assert!(world.guard().register_or_retry_prepared().is_err());
            assert_eq!(world.calls.get(), 0);
        }
        // 5. Claimed generation with NotRegistered must NEVER retry from absence.
        {
            let world = World::new(true);
            let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
            world.store.claim_launch(&world.binding, soon())?;
            world.status.set(Status::NotRegistered);
            world.helper_running.set(Some(false));
            assert!(world.guard().register_or_retry_prepared().is_err());
            assert_eq!(world.calls.get(), 0);
        }
        // 6. Native record appears between initial check and register call.
        {
            let world = World::new(true);
            let _dropped = world.store.dispatch_launch(&world.binding, soon())?;
            world.status.set(Status::NotRegistered);
            world.helper_running.set(Some(false));
            world.change.set(true);
            assert!(world.guard().register_or_retry_prepared().is_err());
            assert_eq!(world.calls.get(), 0);
        }
        Ok(())
    }
}
