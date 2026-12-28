#[cfg(target_os = "linux")]
use super::linux_runtime;
use super::{
    destination, destination_name, draw_sync_fixture, mac_direct_state, perform,
    perform_with_locations, serve_paired, shared, suspend, sync_fixture_init,
    sync_refresh_interval, user_error, BackgroundSync, ControllerGuard, Epoch, Operation, Output,
    SyncSettings, TestPortable, TestSyncState, TestWorker,
};
use crate::{reader_features, reader_history};
use ::core::prelude::v1::test;
use gpui::{
    px, size, AppContext, Context, Modifiers, ScrollHandle, TestAppContext, VisualTestContext,
    Window,
};
use gpui_component::{input::InputState, Root, WindowExt};
use okilum_sync_controller::direct::{self, Controller, ExistingVault, Snapshot};
use std::path::PathBuf;
use std::{path::Path, time::Duration};

fn fixture(window: &mut Window, cx: &mut Context<SyncSettings>) -> SyncSettings {
    SyncSettings {
        health: Default::default(),
        // Legacy flow fixtures explicitly open their controls; production defaults are tested below.
        presentation: super::presentation::Presentation {
            advanced: true,
            wizard: Some(super::presentation::Step::Start),
            ..Default::default()
        },
        first_sync: Default::default(),
        #[cfg(target_os = "linux")]
        runtimes: vec![],
        vaults: vec![],
        controller: None,
        snapshot: None,
        inspected: None,
        name: Some(cx.new(|cx| InputState::new(window, cx).placeholder("This computer’s name"))),
        invitation: Some(cx.new(|cx| InputState::new(window, cx).placeholder("Paste pairing URL"))),
        selected_peer: None,
        busy: false,
        refreshing: false,
        serving: false,
        epoch: Epoch::default(),
        lifetime: Epoch::default(),
        error: None,
        awaiting_open: None,
        queued: None,
        destination_error: None,
        receiving: false,
        scroll: ScrollHandle::new(),
        #[cfg(target_os = "linux")]
        conflicts: Default::default(),
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2049_previous_connection_message_is_visible_in_settings(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        reader_features::install(directory.path(), cx);
        reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
        cx.set_global(TestWorker(std::sync::Arc::new(|_| {
            Err(super::legacy::PreviousConnection.into())
        })));
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| SyncSettings::new(window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.run_until_parked();
    assert_visible(visual, "sync-error");
    view.update(visual, |view, _| {
        assert_eq!(view.error.as_deref(), Some(super::legacy::MESSAGE));
        assert!(view.controller.is_none());
    });
}

#[gpui::test]
fn reader_settings_sync_validates_before_starting_any_controller(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| fixture(window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.run_until_parked();
    for redeem in [false, true] {
        view.update(visual, |view, cx| view.start_pairing(redeem, cx));
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(view.error.as_ref().unwrap().contains("name"));
            assert!(view.controller.is_none());
            assert!(!view.busy);
        });
    }
}

#[test]
fn reader_settings_sync_nonempty_and_expired_errors_have_actionable_recovery() {
    let nonempty = user_error(&anyhow::anyhow!("unknown nonempty destination"));
    assert!(nonempty.contains("Your files have not changed"));
    assert!(nonempty.contains("lossless merge preview"));
    let expired = user_error(&anyhow::anyhow!("invitation expired"));
    assert!(expired.contains("Create a new one"));
    let secret = "okilum://pair/private-token";
    assert!(!user_error(&anyhow::anyhow!(secret)).contains(secret));
}

#[test]
fn issue3764_share_on_a_synced_vault_opens_existing_review() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let controller = Controller::open(directory.path().join("direct"), vec![])?;
    let vault = directory.path().join("vault-b");
    std::fs::create_dir(&vault)?;
    let plain = super::route_existing_share(&controller, Operation::Share(vault.clone()))?;
    assert!(matches!(plain, Operation::Share(path) if path == vault));
    std::fs::create_dir(vault.join(".stfolder"))?;
    let routed = super::route_existing_share(&controller, Operation::Share(vault.clone()))?;
    assert!(matches!(routed, Operation::Inspect(path) if path == vault));
    let read = super::route_existing_share(&controller, Operation::Read)?;
    assert!(matches!(read, Operation::Read));
    Ok(())
}

#[test]
fn issue3764_share_and_received_vault_errors_are_not_connection_failures() {
    let fallback = "Check the connection on both computers";
    for (error, expected) in [
        (
            anyhow::anyhow!("existing Syncthing vault requires Choose existing synced vault")
                .context("share vault /synthetic/vault-b using /synthetic/state"),
            "already belongs to Syncthing",
        ),
        (
            anyhow::anyhow!("Use Choose existing synced vault for an external Mac Sync connection"),
            "already belongs to Syncthing",
        ),
        (
            anyhow::anyhow!("select the managed Sync connection before sharing"),
            "bundled Sync connection",
        ),
        (
            anyhow::anyhow!("Ignore policy needs review before excluding interrupted .okilum-create files; custom rules were preserved"),
            ".stignore needs review",
        ),
        (
            anyhow::anyhow!("owned replica membership changed"),
            "changed outside Okilum",
        ),
        (
            anyhow::anyhow!("owned replica configuration witness changed"),
            "changed outside Okilum",
        ),
    ] {
        let message = user_error(&error);
        assert!(message.contains(expected), "{error:#}: {message}");
        assert!(!message.contains(fallback), "{error:#}: {message}");
    }
}

#[test]
fn issue3764_refresh_failure_reaches_the_diagnostic_log_once() {
    let event = super::refresh_failure_event("refresh", None, Some("owned replica changed"))
        .expect("a new refresh failure is logged");
    assert_eq!(event["action"], "refresh");
    assert_eq!(event["stage"], "refresh");
    assert_eq!(event["error"], "owned replica changed");
    assert!(super::refresh_failure_event(
        "refresh",
        Some("owned replica changed"),
        Some("owned replica changed")
    )
    .is_none());
    assert!(super::refresh_failure_event(
        "refresh",
        Some("owned replica changed"),
        Some("daemon inventory is incomplete")
    )
    .is_some());
    assert!(super::refresh_failure_event("refresh", None, None).is_none());
}

#[test]
fn issue2589_mac_first_add_mints_url_without_runtime_or_approval() -> anyhow::Result<()> {
    use std::cell::Cell;
    let directory = tempfile::tempdir()?;
    let controller = Controller::open(directory.path().join("direct"), vec![])?;
    let called = Cell::new(false);
    for operation in [
        Operation::EnterPairing,
        Operation::Begin("First Mac".into()),
    ] {
        super::prepare_native_runtime(&controller, &operation, |_| {
            called.set(true);
            anyhow::bail!("macOS Sync approval required")
        })?;
    }
    assert!(
        !called.get(),
        "Settings and Add computer cannot start a login item"
    );
    let invitation =
        controller.begin_pairing_at("First Mac", "127.0.0.1:0".parse()?, "127.0.0.1".parse()?)?;
    assert!(invitation.offer_url.is_some());
    let error = super::prepare_native_runtime(
        &controller,
        &Operation::Redeem("private-url".into(), "Mac".into()),
        |_| {
            called.set(true);
            anyhow::bail!("macOS Sync approval required")
        },
    )
    .unwrap_err();
    assert!(
        called.get(),
        "receiving still requires authenticated runtime preparation"
    );
    assert!(user_error(&error).contains("Login Items"));
    assert!(user_error(&anyhow::anyhow!("Sync is disabled")).contains("Modules"));
    Ok(())
}

fn snapshot(pending: Option<direct::Pending>) -> Snapshot {
    Snapshot {
        computers: vec![],
        pending_removals: 0,
        policy_warnings: vec![],
        history_warnings: vec![],
        history_retention: vec![],
        offer_url: None,
        preparing: false,
        pending,
        peers: vec![],
        catalog: vec![],
        attached: vec![],
        shared: vec![],
        status: "Waiting for confirmation".into(),
    }
}

#[gpui::test]
fn reader_settings_sync_only_the_inviting_computer_can_confirm(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.snapshot = Some(snapshot(Some(direct::Pending {
                request_id: uuid::Uuid::new_v4(),
                incoming: false,
                name: "Neo14".into(),
                device_id: "new-device".into(),
                fingerprint: "new-identity".into(),
            })));
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-cancel-request").is_some(),
        "positive control: outgoing request rendered"
    );
    assert!(visual.debug_bounds("sync-approve-computer").is_none());
    view.update(visual, |view, cx| {
        view.snapshot
            .as_mut()
            .unwrap()
            .pending
            .as_mut()
            .unwrap()
            .incoming = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-approve-computer").is_some(),
        "positive control: incoming request has explicit approval"
    );
    assert!(visual.debug_bounds("sync-reject-computer").is_some());
    assert!(visual.debug_bounds("sync-cancel-request").is_none());
}

#[gpui::test]
fn reader_settings_sync_catalog_requires_a_selected_paired_computer(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let peer = uuid::Uuid::new_v4();
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            let mut saved = snapshot(None);
            saved.peers.push(direct::Peer {
                id: peer,
                name: "Existing computer".into(),
                device_id: "peer-device".into(),
            });
            saved.catalog.push(direct::Vault {
                id: "vault-id".into(),
                label: "Work notes".into(),
            });
            view.snapshot = Some(saved);
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.run_until_parked();
    // A catalog cannot appear against an unselected or previous computer.
    assert!(
        visual.debug_bounds("sync-panel").is_some(),
        "positive control: settings rendered"
    );
    assert!(visual.debug_bounds("sync-authorized-catalog").is_none());
    assert!(view.read_with(visual, |view, _| view.selected_peer.is_none()));
    view.update(visual, |view, cx| {
        view.selected_peer = Some(peer);
        view.presentation.wizard = Some(super::presentation::Step::Vaults);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-authorized-catalog").is_some(),
        "positive control: selected authorized catalog renders"
    );
    view.read_with(visual, |view, _| {
        assert_eq!(
            view.snapshot.as_ref().unwrap().catalog[0].label,
            "Work notes"
        );
        assert!(
            view.controller.is_none(),
            "displaying the catalog never starts sync"
        );
    });
}

#[gpui::test]
fn reader_settings_sync_suspend_revokes_a_real_listener_and_retained_controller(
    cx: &mut TestAppContext,
) {
    cx.update(crate::test_init);
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("controller"), vec![]).unwrap();
    let snapshot = controller
        .begin_pairing_at(
            "Existing computer",
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1".parse().unwrap(),
        )
        .unwrap();
    let url = url::Url::parse(snapshot.offer_url.as_ref().unwrap()).unwrap();
    let endpoint: std::net::SocketAddr = url.path().trim_start_matches('/').parse().unwrap();
    // Positive control: the real application listener owns the address before suspend.
    assert!(std::net::TcpListener::bind(endpoint).is_err());
    let retained = controller.clone();
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.controller = Some(controller);
            view.snapshot = Some(snapshot);
            view
        });
        cx.set_global(BackgroundSync(view.clone()));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.update(|_, cx| suspend(cx));
    assert!(
        retained.snapshot().is_err(),
        "retained background clones lose permission immediately"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if std::net::TcpListener::bind(endpoint).is_ok() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "application listener must release its address"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    view.read_with(visual, |view, _| {
        assert!(view.controller.is_none());
        assert!(view.snapshot.is_none());
        assert!(!view.busy);
    });
    // No Syncthing configuration, process or canonical vault exists in this fixture.
}

/// Wait until a shut-down controller's connection workers let go of its journal
/// and pairing address, as when the previous app run has exited.
fn released(state: &Path, endpoint: std::net::SocketAddr) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while Controller::open(state.to_owned(), vec![]).is_err()
        || std::net::TcpListener::bind(endpoint).is_err()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "previous owner kept the journal"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn issue2589_running_app_serves_paired_computers_without_opening_settings(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let directory = tempfile::tempdir().unwrap();
    let profile = |name: &str| {
        let sync = directory.path().join(name).join("sync");
        std::fs::create_dir_all(&sync).unwrap();
        sync.join("direct")
    };
    let (paired, unpaired, never) = (profile("paired"), profile("unpaired"), profile("never"));
    drop(Controller::open(unpaired.clone(), vec![]).unwrap());
    // The other computer, paired with this one by a real invitation.
    let other = Controller::open(profile("other"), vec![]).unwrap();
    let (peer, endpoint) = {
        let this = Controller::open(paired.clone(), vec![]).unwrap();
        let url = this
            .begin_pairing_at(
                "Desktop",
                "127.0.0.1:0".parse().unwrap(),
                "127.0.0.1".parse().unwrap(),
            )
            .unwrap()
            .offer_url
            .unwrap();
        other.redeem(&url, "Laptop").unwrap();
        this.approve(this.snapshot().unwrap().pending.unwrap().request_id)
            .unwrap();
        let peers = other.refresh_pairing().unwrap().peers;
        assert_eq!(peers.len(), 1, "positive control: computers are paired");
        assert!(other.catalog(peers[0].id).is_ok(), "positive control");
        this.shutdown();
        let endpoint: std::net::SocketAddr =
            url::Url::parse(&url).unwrap().path()[1..].parse().unwrap();
        (peers[0].id, endpoint)
    };
    // The app starts later: nothing answers until it serves again.
    released(&paired, endpoint);
    assert!(other.catalog(peer).is_err(), "no listener before the app");

    let opened = std::sync::Arc::new(std::sync::Mutex::new(0));
    let recorded = opened.clone();
    let journal = paired.clone();
    cx.update(|cx| {
        reader_features::install(directory.path(), cx);
        cx.set_global(TestSyncState(paired.clone()));
        // Production `perform_scoped`, with this fixture's journal and no Syncthing.
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            assert!(
                matches!(operation, Operation::Read),
                "serving never starts pairing"
            );
            *recorded.lock().unwrap() += 1;
            let journal = journal.clone();
            perform_with_locations(None, operation, &Epoch::default().ticket(), || {
                Ok((journal, vec![]))
            })
        })));
        serve_paired(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert!(!cx.has_global::<BackgroundSync>(), "Sync is off"));

    for state in [&never, &unpaired] {
        cx.update(|cx| {
            cx.set_global(TestSyncState(state.clone()));
            if reader_features::enabled(reader_features::Feature::Sync, cx) {
                serve_paired(cx);
            } else {
                // Turning Sync on starts serving the same way.
                reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                reader_features::enabled(reader_features::Feature::Sync, cx),
                "positive control: Sync is on"
            );
            assert!(
                !cx.has_global::<BackgroundSync>(),
                "{state:?} pairs no computer"
            );
        });
    }
    assert!(!never.exists(), "the check never creates Sync state");
    assert_eq!(*opened.lock().unwrap(), 0, "no controller was opened");

    // App start with a paired computer: no window, no Settings.
    cx.update(|cx| {
        cx.set_global(TestSyncState(paired.clone()));
        serve_paired(cx);
    });
    cx.run_until_parked();
    let view = cx.update(|cx| cx.global::<BackgroundSync>().0.clone());
    cx.read(|cx| {
        let view = view.read(cx);
        assert!(view.controller.is_some() && view.error.is_none());
        assert_eq!(view.snapshot.as_ref().unwrap().peers.len(), 1);
        assert!(view.name.is_none(), "no window was needed");
    });
    assert!(
        other.catalog(peer).unwrap().is_empty(),
        "the other computer gets this computer's catalog"
    );
    assert_eq!(*opened.lock().unwrap(), 1);

    // Settings → Sync reuses that controller: no second open or listener.
    let window = cx.add_empty_window();
    let settings = window.update(shared);
    window.run_until_parked();
    assert!(settings == view, "Settings shows the serving controller");
    window.update(|_, cx| {
        let view = view.read(cx);
        assert!(view.name.is_some() && view.invitation.is_some());
        assert!(view.controller.is_some() && !view.busy);
    });
    assert_eq!(*opened.lock().unwrap(), 1, "one controller per app");
    assert!(other.catalog(peer).is_ok());

    // The Sync switch stops serving and turning it on serves again.
    window.update(|_, cx| reader_features::set_enabled(reader_features::Feature::Sync, false, cx));
    released(&paired, endpoint);
    assert!(other.catalog(peer).is_err(), "Sync off answers nobody");
    window.update(|_, cx| reader_features::set_enabled(reader_features::Feature::Sync, true, cx));
    window.run_until_parked();
    assert_eq!(*opened.lock().unwrap(), 2);
    assert!(other.catalog(peer).is_ok(), "serving resumed with Sync");
    window.update(|_, cx| suspend(cx));
    other.shutdown();
}

#[test]
fn direct_metadata_parent_is_private_without_creating_managed_sync_state() -> anyhow::Result<()> {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let root = tempfile::tempdir()?;
    let managed = root.path().join("Okilum/Sync");
    let direct = mac_direct_state(&managed)?;
    assert_eq!(direct, root.path().join("Okilum/SyncDirect"));
    assert!(!managed.exists());
    assert!(!direct.exists());
    let parent = managed.parent().unwrap();
    assert_eq!(std::fs::metadata(parent)?.mode() & 0o777, 0o700);
    // #2589: the platform-created 0755 app folder is tightened, not rejected.
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))?;
    assert_eq!(
        mac_direct_state(&managed)?,
        root.path().join("Okilum/SyncDirect")
    );
    assert_eq!(std::fs::metadata(parent)?.mode() & 0o777, 0o700);
    let alias = root.path().join("linked");
    symlink(parent, &alias)?;
    assert!(mac_direct_state(&alias.join("Sync")).is_err());
    assert!(!managed.exists());
    Ok(())
}

#[test]
fn preparing_receive_continues_refresh_after_pairing_finishes() {
    let mut value = snapshot(None);
    assert!(!sync_refresh_interval(&value).is_some());
    value.preparing = true;
    assert!(sync_refresh_interval(&value).is_some());
    value.preparing = false;
    value.offer_url = Some("fixture-only invitation".into());
    assert!(sync_refresh_interval(&value).is_some());
    value.offer_url = None;
    assert!(!sync_refresh_interval(&value).is_some());
}

#[test]
fn malformed_pairing_is_rejected_before_locations_or_bootstrap() {
    let error = perform(
        None,
        Operation::Redeem("not a URL".into(), "New computer".into()),
    )
    .err()
    .expect("invalid URL must fail preflight");
    assert!(error.to_string().contains("URL"));
    let error = perform(None, Operation::Begin("bad\nname".into()))
        .err()
        .expect("invalid name must fail preflight");
    assert_eq!(error.to_string(), "invalid computer name");
}

#[gpui::test]
fn invalid_pasted_pairing_url_never_starts_controller(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| fixture(window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    view.update_in(visual, |view, window, cx| {
        view.name
            .as_ref()
            .unwrap()
            .update(cx, |input, cx| input.set_value("New computer", window, cx));
        view.invitation
            .as_ref()
            .unwrap()
            .update(cx, |input, cx| input.set_value("not a URL", window, cx));
        view.start_pairing(true, cx);
        assert!(view.error.is_some());
        assert!(view.controller.is_none());
        assert!(!view.busy);
        assert_eq!(
            view.epoch.current(),
            0,
            "no background operation was dispatched"
        );
    });
}

#[test]
fn controller_opened_after_sync_suspend_is_revoked_before_publication() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let epoch = Epoch::default();
    let ticket = epoch.begin();
    // Suspend while open is in progress, before the view has any handle to stop.
    epoch.invalidate();
    let controller = Controller::open(root.path().join("direct"), vec![])?;
    let retained = controller.clone();
    assert!(
        retained.snapshot().is_ok(),
        "positive control: open is usable"
    );
    {
        let guard = ControllerGuard {
            ticket,
            controller: controller.clone(),
        };
        assert!(guard.check().is_err());
    }
    assert!(
        retained.snapshot().is_err(),
        "stale clones must lose access"
    );
    drop(retained);
    drop(controller);

    let fresh = epoch.begin();
    let controller = Controller::open(root.path().join("direct"), vec![])?;
    {
        let guard = ControllerGuard {
            ticket: fresh,
            controller: controller.clone(),
        };
        guard.check()?;
    }
    assert!(
        controller.snapshot().is_ok(),
        "fresh completion remains usable"
    );
    controller.shutdown();
    Ok(())
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn reader_settings_sync_lists_an_ordinary_vault_and_shared_state(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let path = PathBuf::from("/ordinary-vault");
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = None;
            view.vaults = vec![path.clone()];
            view.snapshot = Some(snapshot(None));
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.simulate_resize(size(px(1000.), px(1400.)));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-share-vault-0").is_some(),
        "ordinary vault action missing"
    );
    assert!(
        visual.debug_bounds("sync-inspect-existing").is_some(),
        "existing replica action missing"
    );
    view.update(visual, |view, cx| {
        view.snapshot.as_mut().unwrap().shared.push(path.clone());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-share-vault-0").is_some(),
        "shared state disappeared"
    );
    view.read_with(visual, |view, _| {
        assert!(view.snapshot.as_ref().unwrap().shared.contains(&path));
        assert!(!view.busy);
    });
}

// Replace only the blocking platform/controller boundary. Clicks, completion
// publication, timer scheduling, feature consent and Settings layout are real.
fn guided_worker(
    cx: &mut TestAppContext,
    states: Vec<Snapshot>,
) -> std::sync::Arc<std::sync::Mutex<Vec<&'static str>>> {
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let states = std::sync::Mutex::new(std::collections::VecDeque::from(states));
    let calls = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let recorded = calls.clone();
    cx.update(|cx| {
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            let _keep_directory = &directory;
            let selected_destination = match &operation {
                Operation::Attach(_, _, path) | Operation::AttachNew(_, _, path) => {
                    Some(path.clone())
                }
                _ => None,
            };
            let tag = match operation {
                Operation::EnterPairing => "enter",
                Operation::Read => "read",
                Operation::Begin(_) => "offer",
                Operation::Redeem(_, _) => "connect",
                Operation::Approve(_) => "approve",
                Operation::Retention(_, _) => "retention",
                _ => "other",
            };
            recorded.lock().unwrap().push(tag);
            let mut states = states.lock().unwrap();
            let snapshot = if states.len() > 1 {
                states.pop_front().unwrap()
            } else {
                states.front().unwrap().clone()
            };
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error: None,
                diagnostic: None,
                controller: controller.clone(),
                snapshot,
                inspected: None,
                selected_destination,
                first_sync: Default::default(),
                #[cfg(target_os = "linux")]
                runtimes: vec![linux_runtime::Choice {
                    identity: okilum_sync_controller::daemon::DaemonIdentity {
                        config_file: PathBuf::from("/fixture-managed/config.xml"),
                        device_id: "fixture-device".into(),
                        certificate_hash: "fixture-certificate".into(),
                    },
                    folders: 0,
                    managed: true,
                    selected: true,
                    network: None,
                    availability: linux_runtime::Availability::Selectable,
                }],
                vaults: (0..12)
                    .map(|i| PathBuf::from(format!("/fixture-vault-{i}")))
                    .collect(),
            })
        })))
    });
    calls
}

fn assert_visible(visual: &mut VisualTestContext, selector: &'static str) {
    draw_sync_fixture(visual);
    let panel = visual
        .debug_bounds("sync-panel")
        .expect("Sync panel is rendered");
    let viewport = visual.update(|window, _| window.viewport_size());
    assert!(
        panel.top() >= px(0.)
            && panel.left() >= px(0.)
            && panel.bottom() <= viewport.height
            && panel.right() <= viewport.width,
        "panel {panel:?} exceeds window viewport {viewport:?}"
    );
    let element = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    assert!(
        element.size.height > px(0.) && element.size.width > px(0.),
        "empty {selector}"
    );
    assert!(
        element.top() >= px(0.)
            && element.bottom() <= viewport.height
            && element.left() >= px(0.)
            && element.right() <= viewport.width,
        "{selector} {element:?} outside window {viewport:?} (native dialogs may cover the sidebar)"
    );
}

#[gpui::test]
fn issue2042_last_peer_removal_refreshes_until_ack_then_stops(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let mut waiting = snapshot(None);
    waiting.pending_removals = 1;
    assert!(
        waiting.peers.is_empty(),
        "last-peer removal regression control"
    );
    let calls = guided_worker(cx, vec![waiting, snapshot(None)]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.run(Operation::Read, cx);
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    assert_eq!(
        view.read_with(visual, |view, _| view
            .snapshot
            .as_ref()
            .unwrap()
            .pending_removals),
        1
    );
    assert_eq!(*calls.lock().unwrap(), vec!["read"]);
    visual.executor().advance_clock(Duration::from_secs(3));
    visual.run_until_parked();
    assert_eq!(
        view.read_with(visual, |view, _| view
            .snapshot
            .as_ref()
            .unwrap()
            .pending_removals),
        0
    );
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "read"],
        "ACK must arrive without Check again or a remaining peer"
    );
    visual.executor().advance_clock(Duration::from_secs(60));
    visual.run_until_parked();
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "read"],
        "completed removal must stop idle polling"
    );
}

#[gpui::test]
fn guided_first_run_waiting_then_catalog_arrives_from_timer(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let id = uuid::Uuid::new_v4();
    let waiting = snapshot(Some(direct::Pending {
        request_id: id,
        incoming: false,
        name: "Laptop".into(),
        device_id: "device".into(),
        fingerprint: "key".into(),
    }));
    let mut ready = snapshot(None);
    ready.status = "Ready".into();
    ready.peers.push(direct::Peer {
        id,
        name: "Desktop".into(),
        device_id: "device".into(),
    });
    ready.catalog.push(direct::Vault {
        id: "notes".into(),
        label: "Work notes".into(),
    });
    let calls = guided_worker(cx, vec![waiting, ready]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.run(Operation::Read, cx);
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    assert_visible(visual, "sync-cancel-request");
    assert!(visual.debug_bounds("sync-authorized-catalog").is_none());
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert_visible(visual, "sync-authorized-catalog");
    assert_visible(visual, "sync-new-vault-folder-0");
    root.read_with(visual, |root, cx| {
        let view = root.view().clone().downcast::<SyncSettings>().unwrap();
        assert_eq!(view.read(cx).selected_peer, Some(id));
    });
    assert_eq!(*calls.lock().unwrap(), vec!["read", "read"]);
    // Completed pairing returns to the normal interval.
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert_eq!(calls.lock().unwrap().len(), 2);
    visual.executor().advance_clock(Duration::from_secs(28));
    visual.run_until_parked();
    assert_eq!(calls.lock().unwrap().len(), 3);
}

#[test]
fn guided_first_run_destination_proposal_is_one_safe_home_component() {
    assert_eq!(destination_name("Work notes"), "Work notes");
    assert_eq!(destination_name("../../Work\\notes\n"), "Worknotes");
    assert_eq!(destination_name(".."), "Notes");
    assert_eq!(
        Path::new(&destination_name("/absolute/path"))
            .components()
            .count(),
        1
    );
}

#[gpui::test]
async fn guided_first_run_folder_picker_survives_refresh_and_revokes_on_disable(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::test_init(cx);
        cx.set_reduce_motion(true);
    });
    let directory = tempfile::tempdir().unwrap();
    let peer = uuid::Uuid::new_v4();
    let mut ready = snapshot(None);
    ready.peers.push(direct::Peer {
        id: peer,
        name: "Desktop".into(),
        device_id: "device".into(),
    });
    ready.catalog.push(direct::Vault {
        id: "notes".into(),
        label: "Work notes".into(),
    });
    let calls = guided_worker(cx, vec![ready]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = Some(super::presentation::Step::Vaults);
            view.run(Operation::Read, cx);
            view
        });
        cx.set_global(BackgroundSync(view.clone()));
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual
        .condition(&view, |view, _| !view.busy && view.snapshot.is_some())
        .await;
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    let pick = visual.debug_bounds("sync-new-vault-folder-0").unwrap();
    visual.simulate_click(pick.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.did_prompt_for_paths(),
        "positive control: real folder dialog opened"
    );
    visual.executor().advance_clock(Duration::from_secs(30));
    visual.run_until_parked();
    visual.condition(&view, |view, _| !view.busy).await;
    visual.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![directory.path().join("Work notes")])
    });
    visual.run_until_parked();
    visual
        .condition(&view, |view, _| {
            view.presentation.destinations.contains_key("notes")
        })
        .await;
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "read"],
        "choosing a folder does not start sharing"
    );
    let start = visual.debug_bounds("sync-start-first-transfer").unwrap();
    visual.simulate_click(start.center(), Modifiers::default());
    visual.run_until_parked();
    visual.condition(&view, |view, _| !view.busy).await;
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "read", "other"],
        "background refresh must not discard the accepted local folder"
    );
    let more = visual.debug_bounds("sync-choose-more-vaults").unwrap();
    visual.simulate_click(more.center(), Modifiers::default());
    visual.run_until_parked();
    let pick = visual.debug_bounds("sync-new-vault-folder-0").unwrap();
    visual.simulate_click(pick.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.did_prompt_for_paths());
    visual.update(|_, cx| reader_features::set_enabled(reader_features::Feature::Sync, false, cx));
    visual.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![directory.path().join("Late choice")])
    });
    visual.run_until_parked();
    assert_eq!(
        calls.lock().unwrap().len(),
        3,
        "disabled Sync must ignore a late dialog answer"
    );
}

#[cfg(target_os = "linux")]
#[path = "labels_tests.rs"]
mod labels_tests;

#[cfg(target_os = "linux")]
fn network_choice(managed: bool, local: bool) -> linux_runtime::Choice {
    linux_runtime::Choice {
        identity: okilum_sync_controller::daemon::DaemonIdentity {
            config_file: PathBuf::from("/fixture/config.xml"),
            device_id: "fixture-device".into(),
            certificate_hash: "fixture-certificate".into(),
        },
        folders: 2,
        managed,
        selected: true,
        network: Some(okilum_sync_controller::network_policy::State {
            global_discovery: !local,
            relays: !local,
            nat: !local,
            stun: !local,
        }),
        availability: linux_runtime::Availability::Selectable,
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn sync_network_switch_dispatches_selected_identity_and_publishes_readback(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let recorded = calls.clone();
    cx.update(|cx| {
        crate::test_init(cx);
        reader_features::install(directory.path(), cx);
        reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            let Operation::Network(identity, policy) = operation else {
                panic!("unexpected operation")
            };
            assert_eq!(identity, network_choice(true, false).identity);
            recorded.lock().unwrap().push(policy);
            let local =
                policy == okilum_sync_controller::network_policy::Policy::LocalNetworkAndVpn;
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error: None,
                diagnostic: None,
                controller: controller.clone(),
                snapshot: snapshot(None),
                inspected: None,
                selected_destination: None,
                first_sync: Default::default(),
                runtimes: vec![network_choice(true, local)],
                vaults: vec![],
            })
        })));
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = None;
            view.runtimes = vec![network_choice(true, false)];
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    for local in [true, false] {
        visual.simulate_resize(size(px(1000.), px(1800.)));
        visual.run_until_parked();
        let switch = visual
            .debug_bounds("sync-network-local-only")
            .expect("managed switch");
        visual.simulate_click(switch.center(), Modifiers::default());
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(!view.busy);
            assert_eq!(
                view.runtimes[0].network.as_ref().unwrap().local_only(),
                local
            );
        });
    }
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            okilum_sync_controller::network_policy::Policy::LocalNetworkAndVpn,
            okilum_sync_controller::network_policy::Policy::PublicDiscoveryAndRelays,
        ]
    );
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn sync_network_external_connection_has_no_mutating_switch(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = None;
            view.runtimes = vec![network_choice(false, false)];
            view
        });
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1000.), px(1800.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-network-local-only").is_none());
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    view.update(visual, |view, cx| {
        view.runtimes[0].managed = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-network-local-only").is_some(),
        "positive control: same rendered connection offers switch only when managed"
    );
}

#[gpui::test]
fn sync_new_destination_picker_answer_during_refresh_is_not_dropped(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let root_dir = tempfile::tempdir().unwrap();
    let peer = uuid::Uuid::new_v4();
    let calls = guided_worker(cx, vec![snapshot(None)]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| fixture(window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    view.update(visual, |view, cx| {
        view.choose_vault_folder(peer, "notes".into(), "Notes", cx);
        // The periodic Read can be in flight when the native dialog answers.
        view.busy = true;
    });
    assert!(visual.did_prompt_for_paths(), "production picker opened");
    visual.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![root_dir.path().join("Notes")])
    });
    visual.run_until_parked();
    assert!(
        calls.lock().unwrap().is_empty(),
        "selection waits for current IO"
    );
    view.update(visual, |view, cx| {
        view.busy = false;
        view.run(Operation::Read, cx);
    });
    visual.run_until_parked();
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "other"],
        "completion of Read must dispatch the accepted destination exactly once"
    );
    visual.update(|_, cx| cx.set_global(BackgroundSync(view.clone())));
    view.update(visual, |view, cx| {
        view.choose_vault_folder(peer, "notes".into(), "Notes", cx);
        view.busy = true;
    });
    assert!(visual.did_prompt_for_paths());
    visual.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![root_dir.path().join("Revoked notes")])
    });
    visual.run_until_parked();
    view.read_with(visual, |view, _| assert!(view.queued.is_some()));
    visual.update(|_, cx| reader_features::set_enabled(reader_features::Feature::Sync, false, cx));
    view.read_with(visual, |view, _| assert!(view.queued.is_none()));
    assert_eq!(*calls.lock().unwrap(), vec!["read", "other"]);
    assert!(!root_dir.path().join("Revoked notes").exists());
}

#[gpui::test]
async fn sync_new_destination_failure_is_visible_beside_vault_after_refresh(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    let peer = uuid::Uuid::new_v4();
    let mut ready = snapshot(None);
    ready.peers.push(direct::Peer {
        id: peer,
        name: "Source".into(),
        device_id: "source".into(),
    });
    ready.catalog.push(direct::Vault {
        id: "notes".into(),
        label: "Notes".into(),
    });
    let controller = Controller::open(directory.path().join("state"), vec![]).unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    cx.update(|cx| {
        let calls = calls.clone();
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            if let Operation::AttachNew(_, _, path) = operation {
                calls.lock().unwrap().push("attach");
                destination::prepare(&path)?;
                anyhow::bail!("positive control: invalid destination unexpectedly accepted");
            }
            calls.lock().unwrap().push("read");
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error: None,
                diagnostic: None,
                controller: controller.clone(),
                snapshot: ready.clone(),
                inspected: None,
                selected_destination: None,
                first_sync: Default::default(),
                #[cfg(target_os = "linux")]
                runtimes: vec![],
                vaults: vec![],
            })
        })));
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = Some(super::presentation::Step::Vaults);
            view.run(Operation::Read, cx);
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual
        .condition(&view, |view, _| !view.busy && view.snapshot.is_some())
        .await;
    draw_sync_fixture(visual);
    let pick = visual.debug_bounds("sync-new-vault-folder-0").unwrap();
    visual.simulate_click(pick.center(), Modifiers::default());
    assert!(visual.did_prompt_for_paths());
    visual.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![directory.path().join("absent/Notes")])
    });
    visual
        .condition(&view, |view, _| {
            view.presentation.destinations.contains_key("notes")
        })
        .await;
    draw_sync_fixture(visual);
    let start = visual.debug_bounds("sync-start-first-transfer").unwrap();
    visual.simulate_click(start.center(), Modifiers::default());
    visual.condition(&view, |view, _| !view.busy).await;
    draw_sync_fixture(visual);
    assert_eq!(*calls.lock().unwrap(), vec!["read", "attach"]);
    assert!(visual.debug_bounds("sync-destination-error-0").is_some());
    view.read_with(visual, |view, _| {
        assert!(view.error.as_ref().unwrap().contains("local folder"));
        assert!(!view.busy);
        assert!(view.awaiting_open.is_none());
    });
    view.update(visual, |view, cx| view.run(Operation::Read, cx));
    visual.condition(&view, |view, _| !view.busy).await;
    draw_sync_fixture(visual);
    assert!(
        visual.debug_bounds("sync-destination-error-0").is_some(),
        "refresh preserves actionable failure"
    );
    assert!(!directory.path().join("absent").exists());
}

/// #3159: a periodic refresh on Windows takes seconds every 30 s. Clicks made
/// while it runs must stay possible and must reach the controller.
#[gpui::test]
async fn sync_3159_start_first_sync_during_background_refresh_is_queued(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("Notes");
    std::fs::create_dir(&destination).unwrap();
    let peer = uuid::Uuid::new_v4();
    let mut ready = snapshot(None);
    ready.status = "Ready".into();
    ready.peers.push(direct::Peer {
        id: peer,
        name: "Source".into(),
        device_id: "source".into(),
    });
    ready.catalog.push(direct::Vault {
        id: "notes".into(),
        label: "Notes".into(),
    });
    let controller = Controller::open(directory.path().join("state"), vec![]).unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    cx.update(|cx| {
        let calls = calls.clone();
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            calls.lock().unwrap().push(match operation {
                Operation::Read => "read",
                Operation::ReviewDestination(..) => "review",
                _ => "other",
            });
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error: None,
                diagnostic: None,
                controller: controller.clone(),
                snapshot: ready.clone(),
                inspected: None,
                selected_destination: None,
                first_sync: Default::default(),
                #[cfg(target_os = "linux")]
                runtimes: vec![],
                vaults: vec![],
            })
        })));
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = Some(super::presentation::Step::Vaults);
            view.run(Operation::Read, cx);
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual
        .condition(&view, |view, _| !view.busy && view.snapshot.is_some())
        .await;
    draw_sync_fixture(visual);
    let pick = visual.debug_bounds("sync-new-vault-folder-0").unwrap();
    visual.simulate_click(pick.center(), Modifiers::default());
    assert!(visual.did_prompt_for_paths());
    visual.simulate_path_prompt_response(|_| Some(vec![destination.clone()]));
    visual
        .condition(&view, |view, _| {
            view.presentation.destinations.contains_key("notes")
        })
        .await;
    draw_sync_fixture(visual);
    assert_eq!(*calls.lock().unwrap(), vec!["read"]);

    // The 30 s timer fires. Its worker stays in flight: nothing below parks
    // the executor until the click has been delivered.
    view.update(visual, |view, cx| {
        view.refresh_in_background(cx);
        assert!(view.busy && view.refreshing, "the refresh owns the worker");
        assert!(!view.locked(), "a periodic refresh never locks controls");
    });
    for _ in 0..2 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(
        visual.debug_bounds("sync-pending").is_none(),
        "a periodic refresh does not move the page"
    );
    let start = visual.debug_bounds("sync-start-first-transfer").unwrap();
    visual.update(|window, cx| {
        for input in [
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: start.center(),
                modifiers: Modifiers::default(),
                button: gpui::MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            }),
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: start.center(),
                modifiers: Modifiers::default(),
                button: gpui::MouseButton::Left,
                click_count: 1,
            }),
        ] {
            window.dispatch_event(input, cx);
        }
    });
    view.read_with(visual, |view, _| {
        assert!(view.busy && view.refreshing, "the click landed mid-refresh");
        assert!(
            matches!(view.queued, Some(Operation::ReviewDestination(..))),
            "the click is kept, not dropped"
        );
    });
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read"],
        "the action waits for the refresh worker"
    );
    for _ in 0..2 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(
        visual.debug_bounds("sync-start-queued").is_some(),
        "the dialog says the click is waiting"
    );

    visual.run_until_parked();
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "read", "review"],
        "the refresh publishes, then the queued first sync starts exactly once"
    );
    view.read_with(visual, |view, _| {
        assert!(view.queued.is_none());
        assert!(!view.busy && !view.refreshing);
    });

    // Control: an explicit action in flight still locks the button, and a
    // click on it reaches nothing.
    view.update(visual, |view, cx| {
        view.presentation.destinations.insert(
            "notes".into(),
            Operation::Attach(peer, "notes".into(), destination.clone()),
        );
        view.presentation.wizard = Some(super::presentation::Step::Vaults);
        view.run(Operation::Read, cx);
        assert!(view.busy && !view.refreshing && view.locked());
    });
    for _ in 0..2 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(visual.debug_bounds("sync-start-locked").is_some());
    let start = visual.debug_bounds("sync-start-first-transfer").unwrap();
    visual.update(|window, cx| {
        for input in [
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: start.center(),
                modifiers: Modifiers::default(),
                button: gpui::MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            }),
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: start.center(),
                modifiers: Modifiers::default(),
                button: gpui::MouseButton::Left,
                click_count: 1,
            }),
        ] {
            window.dispatch_event(input, cx);
        }
    });
    view.read_with(visual, |view, _| {
        assert!(view.queued.is_none());
        assert!(view.presentation.destinations.contains_key("notes"));
    });
}

#[gpui::test]
fn sync_2419_preparing_shows_setup_and_existing_incompatible_connection_shows_error(
    cx: &mut TestAppContext,
) {
    cx.update(crate::test_init);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.busy = true;
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-pending").is_some());
    assert!(visual.debug_bounds("sync-setup").is_some());
    assert!(visual.debug_bounds("sync-error").is_none());
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.update(|_, cx| {
        cx.set_global(TestWorker(std::sync::Arc::new(|_| {
            anyhow::bail!("unsupported Syncthing version")
        })))
    });
    view.update(visual, |view, cx| {
        view.busy = false;
        view.run(Operation::EnterPairing, cx);
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sync-error").is_some(),
        "positive control: incompatible existing Syncthing reports a real error"
    );
    view.read_with(visual, |view, _| {
        assert!(
            view.error.as_ref().unwrap().contains("Check again"),
            "an unsupported Syncthing release names Check again"
        )
    });
}

#[test]
fn issue_3322_replica_and_version_diagnostics_name_the_action() {
    let replica = user_error(&anyhow::anyhow!("attached replica identity changed"));
    #[cfg(not(target_os = "macos"))]
    {
        assert!(!replica.contains("Fix"), "{replica}");
        assert!(
            replica.contains("Choose the existing Sync connection"),
            "{replica}"
        );
    }
    let version = user_error(&anyhow::anyhow!("unsupported Syncthing version"));
    assert!(version.contains("Check again"), "{version}");
    assert!(!version.contains("Fix"), "{version}");
}

#[test]
fn sync_2419_pairing_cadence_is_fast_and_idle_returns_to_normal() {
    let mut value = snapshot(None);
    assert_eq!(sync_refresh_interval(&value), None);
    value.offer_url = Some("fixture".into());
    assert_eq!(sync_refresh_interval(&value), Some(Duration::from_secs(1)));
    value.offer_url = None;
    value.pending = Some(direct::Pending {
        request_id: uuid::Uuid::new_v4(),
        incoming: false,
        name: "Laptop".into(),
        device_id: "device".into(),
        fingerprint: "key".into(),
    });
    assert_eq!(sync_refresh_interval(&value), Some(Duration::from_secs(1)));
    value.pending = None;
    value.peers.push(direct::Peer {
        id: uuid::Uuid::new_v4(),
        name: "Laptop".into(),
        device_id: "device".into(),
    });
    assert_eq!(sync_refresh_interval(&value), Some(Duration::from_secs(30)));
    value.preparing = true;
    assert_eq!(sync_refresh_interval(&value), Some(Duration::from_secs(2)));
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn sync_2419_real_pairing_timer_skips_full_runtime_inspection(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    let prepared = directory.path().join("prepared");
    std::fs::create_dir(&prepared).unwrap();
    std::fs::write(prepared.join("prepared.json"), b"invalid runtime receipt").unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let offer = controller
        .begin_pairing_at(
            "Desktop",
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1".parse().unwrap(),
        )
        .unwrap();
    controller
        .set_configurations(vec![prepared.join("syncthing/config.xml")])
        .unwrap();
    assert!(
        controller.refresh().is_err(),
        "positive control: full runtime inspection detects the invalid receipt"
    );
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.controller = Some(controller.clone());
            view.snapshot = Some(offer);
            view.schedule_refresh(cx);
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.executor().advance_clock(Duration::from_millis(999));
    visual.run_until_parked();
    view.read_with(visual, |view, _| assert_eq!(view.epoch.current(), 0));
    visual.executor().advance_clock(Duration::from_millis(1));
    visual.run_until_parked();
    view.read_with(visual, |view, _| {
        assert_eq!(view.epoch.current(), 1, "timer really dispatched a worker");
        assert!(!view.busy, "real worker completed");
        assert!(
            view.error.is_none(),
            "pairing must not wait for unrelated runtime inspection"
        );
        assert!(view.snapshot.as_ref().unwrap().offer_url.is_some());
    });
    assert_visible(visual, "sync-copy-url");
    controller.shutdown();
}

#[gpui::test]
fn issue2615_overview_starts_quiet_and_add_opens_a_wizard(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::test_init(cx);
        // Measure the resting modal position, not its first slide-in frame.
        cx.set_reduce_motion(true);
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            view.snapshot = Some(snapshot(None));
            view
        });
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1000.), px(1000.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-empty").is_some());
    assert!(visual.debug_bounds("sync-modal").is_none());
    assert!(visual.debug_bounds("sync-inspect-existing").is_none());
    let add = visual.debug_bounds("sync-add-computer").unwrap();
    visual.simulate_click(add.center(), Modifiers::default());
    visual.run_until_parked();
    let modal = visual.debug_bounds("sync-modal").unwrap();
    assert!(
        modal.top() >= px(100.),
        "uses the standard viewport modal offset: {modal:?}"
    );
    assert!(visual.debug_bounds("sync-create-link").is_some());
    root.read_with(visual, |root, cx| {
        let view = root.view().clone().downcast::<SyncSettings>().unwrap();
        assert!(
            view.read(cx).controller.is_none(),
            "opening a wizard must not create an invitation"
        );
    });
    let close = visual.debug_bounds("sync-close-wizard").unwrap();
    visual.simulate_click(close.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-modal").is_none());
    let advanced = visual.debug_bounds("sync-advanced").unwrap();
    visual.simulate_click(advanced.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-inspect-existing").is_some());
}

#[gpui::test]
fn issue2615_old_catalog_refresh_preserves_add_computer_steps(cx: &mut TestAppContext) {
    use super::presentation::Step;
    cx.update(crate::test_init);
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let mut saved = snapshot(None);
    saved.peers.push(direct::Peer {
        id: uuid::Uuid::new_v4(),
        name: "Previously paired computer".into(),
        device_id: "fixture-device".into(),
    });
    saved.catalog.push(direct::Vault {
        id: "existing-vault".into(),
        label: "Previously received notes".into(),
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            view.snapshot = Some(saved.clone());
            view.invitation.as_ref().unwrap().update(cx, |input, cx| {
                input.set_value("new link being typed", window, cx)
            });
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    for step in [
        Step::Start,
        Step::Paste,
        Step::Expired,
        Step::Existing,
        Step::Progress,
        Step::Computer,
        Step::Vaults,
        Step::Waiting,
    ] {
        view.update(visual, |view, cx| {
            view.presentation.wizard = Some(step);
            view.publish(
                Output {
                    runtime_health: Default::default(),
                    overview: Default::default(),
                    connection_error: None,
                    diagnostic: None,
                    controller: controller.clone(),
                    snapshot: saved.clone(),
                    inspected: None,
                    selected_destination: None,
                    first_sync: Default::default(),
                    #[cfg(target_os = "linux")]
                    runtimes: vec![],
                    vaults: vec![],
                },
                cx,
            );
            assert_eq!(
                view.presentation.wizard,
                Some(if step == Step::Waiting {
                    Step::Vaults
                } else {
                    step
                }),
                "unchanged catalog must preserve {step:?}"
            );
            assert_eq!(
                super::input_text(&view.invitation, cx),
                "new link being typed"
            );
        });
    }
    controller.shutdown();
}

#[gpui::test]
fn issue2615_error_details_are_hidden_until_requested(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            view.error = Some("The other computer could not be reached.".into());
            view.presentation.error_details = Some("read pairing frame length: os error 11".into());
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-error").is_some());
    assert!(visual.debug_bounds("sync-technical-details").is_none());
    let details = visual.debug_bounds("sync-error-details").unwrap();
    visual.simulate_click(details.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-technical-details").is_some());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2615_existing_preview_is_visible_without_opening_advanced(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let vault = ExistingVault {
        daemon: okilum_sync_controller::daemon::DaemonIdentity {
            config_file: directory.path().join("config.xml"),
            device_id: "fixture-device".into(),
            certificate_hash: "fixture-certificate".into(),
        },
        version: "v2.1.7".into(),
        folder_id: "fixture-vault".into(),
        path: directory.path().join("Notes"),
        label: "Existing notes".into(),
        paused: false,
        folder_type: "sendreceive".into(),
        peers: vec![],
        root_identity: None,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        stable_root_identity: None,
    };
    let calls = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let recorded = calls.clone();
    let inspected = vault.clone();
    cx.update(|cx| {
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            let _keep_directory = &directory;
            let mut snapshot = snapshot(None);
            let preview = match operation {
                Operation::Share(_) => {
                    recorded.lock().unwrap().push("share");
                    Some(inspected.clone())
                }
                Operation::Consent(vault) => {
                    recorded.lock().unwrap().push("consent");
                    snapshot.attached.push(*vault);
                    None
                }
                _ => panic!("unexpected existing-connection operation"),
            };
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error: None,
                diagnostic: None,
                controller: controller.clone(),
                snapshot,
                inspected: preview,
                selected_destination: None,
                first_sync: Default::default(),
                runtimes: vec![],
                vaults: vec![],
            })
        })));
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            view.snapshot = Some(snapshot(None));
            view.vaults = vec![vault.path.clone()];
            view
        });
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.run_until_parked();
    let share = visual.debug_bounds("sync-share-vault-0").unwrap();
    visual.simulate_click(share.center(), Modifiers::default());
    visual.run_until_parked();
    assert_visible(visual, "sync-consent-existing");
    assert!(visual.debug_bounds("sync-inspect-existing").is_none());
    let use_connection = visual.debug_bounds("sync-consent-existing").unwrap();
    visual.simulate_click(use_connection.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(*calls.lock().unwrap(), vec!["share", "consent"]);
    assert!(visual.debug_bounds("sync-modal").is_none());
    root.read_with(visual, |root, cx| {
        let view = root.view().clone().downcast::<SyncSettings>().unwrap();
        assert_eq!(view.read(cx).snapshot.as_ref().unwrap().attached.len(), 1);
        assert!(!view.read(cx).presentation.advanced);
    });
}

#[gpui::test]
fn issue2615_reject_does_not_show_an_expired_invitation(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let calls = guided_worker(cx, vec![snapshot(None)]);
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = Some(super::presentation::Step::Link);
            let mut pending = snapshot(Some(direct::Pending {
                request_id: uuid::Uuid::new_v4(),
                incoming: true,
                name: "QA laptop".into(),
                device_id: "synthetic-device".into(),
                fingerprint: "synthetic-fingerprint".into(),
            }));
            pending.offer_url = Some("synthetic-offer".into());
            view.snapshot = Some(pending);
            view
        });
        Root::new(view, window, cx)
    });
    draw_sync_fixture(visual);
    assert_visible(visual, "sync-reject-computer");
    let reject = visual.debug_bounds("sync-reject-computer").unwrap();
    visual.simulate_click(reject.center(), Modifiers::default());
    draw_sync_fixture(visual);
    assert_eq!(*calls.lock().unwrap(), vec!["other"]);
    assert!(visual.debug_bounds("sync-new-link").is_none());
    assert!(visual.debug_bounds("sync-modal").is_none());
}

#[gpui::test]
fn issue2615_computer_vaults_open_observations_before_any_catalog_request(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let calls = guided_worker(cx, vec![snapshot(None)]);
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            let mut saved = snapshot(None);
            saved.peers.push(direct::Peer {
                id: uuid::Uuid::new_v4(),
                name: "QA laptop".into(),
                device_id: "synthetic-device".into(),
            });
            view.snapshot = Some(saved);
            view
        });
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.run_until_parked();
    let vaults = visual.debug_bounds("sync-catalog-0").unwrap();
    visual.simulate_click(vaults.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sync-modal").is_some());
    assert!(visual.debug_bounds("sync-authorized-catalog").is_none());
    assert!(
        calls.lock().unwrap().is_empty(),
        "computer details must not query an inviter's own endpoint"
    );
}

#[gpui::test]
async fn issue2615_expired_source_link_is_recreated_in_one_action_after_receiving(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::test_init(cx);
        cx.set_reduce_motion(true);
    });
    let mut offered = snapshot(None);
    offered.offer_url = Some("synthetic-offer".into());
    let calls = guided_worker(cx, vec![offered]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.receiving = true;
            view.name
                .as_ref()
                .unwrap()
                .update(cx, |input, cx| input.set_value("QA desktop", window, cx));
            view.invitation.as_ref().unwrap().update(cx, |input, cx| {
                input.set_value("old receiver link", window, cx)
            });
            view.start_pairing(false, cx);
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.condition(&view, |view, _| !view.busy).await;
    assert_eq!(*calls.lock().unwrap(), vec!["offer"]);
    view.update(visual, |view, cx| {
        assert!(!view.receiving);
        view.presentation.wizard = Some(super::presentation::Step::Expired);
        view.snapshot.as_mut().unwrap().offer_url = None;
        cx.notify();
    });
    visual.run_until_parked();
    let new_link = visual.debug_bounds("sync-new-link").unwrap();
    visual.simulate_click(new_link.center(), Modifiers::default());
    visual.run_until_parked();
    visual.condition(&view, |view, _| !view.busy).await;
    assert_eq!(*calls.lock().unwrap(), vec!["offer", "offer"]);
    assert!(visual.debug_bounds("sync-copy-url").is_some());
}

#[test]
fn issue2489_mac_source_bootstrap_requires_the_explicit_share_action() -> anyhow::Result<()> {
    use std::cell::Cell;
    let directory = tempfile::tempdir()?;
    let controller = Controller::open(directory.path().join("direct"), vec![])?;
    let fired = Cell::new(false);
    super::prepare_native_runtime(&controller, &Operation::Read, |_| {
        fired.set(true);
        Ok(())
    })?;
    assert!(!fired.get(), "ordinary refresh cannot start a Mac helper");
    let error = super::prepare_native_runtime(
        &controller,
        &Operation::Share(directory.path().join("Notes")),
        |_| {
            fired.set(true);
            anyhow::bail!("macOS Sync approval required")
        },
    )
    .unwrap_err();
    assert!(
        fired.get(),
        "an explicit first Share must exercise managed bootstrap"
    );
    assert!(error.to_string().contains("approval"));
    Ok(())
}

#[gpui::test]
fn issue2489_local_vault_share_is_visible_and_dispatches_on_both_desktops(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Notes");
    std::fs::create_dir(&path).unwrap();
    let controller = Controller::open(root.path().join("direct"), vec![]).unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let recorded = calls.clone();
    let vault = path.clone();
    cx.update(|cx| {
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            let _keep = &root;
            let Operation::Share(selected) = operation else {
                panic!("unexpected action");
            };
            recorded.lock().unwrap().push(selected.clone());
            let mut snapshot = snapshot(None);
            snapshot.shared.push(selected.clone());
            snapshot.attached.push(ExistingVault {
                daemon: okilum_sync_controller::daemon::DaemonIdentity {
                    config_file: vault.join("fixture-config.xml"),
                    device_id: "fixture-device".into(),
                    certificate_hash: "fixture-certificate".into(),
                },
                version: "v2.1.6".into(),
                folder_id: "shared-vault".into(),
                path: selected,
                label: "Notes".into(),
                paused: false,
                folder_type: "sendreceive".into(),
                peers: vec![],
                root_identity: None,
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                stable_root_identity: None,
            });
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error: None,
                diagnostic: None,
                controller: controller.clone(),
                snapshot,
                inspected: None,
                selected_destination: None,
                first_sync: Default::default(),
                #[cfg(target_os = "linux")]
                runtimes: vec![],
                vaults: vec![vault.clone()],
            })
        })))
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            view.snapshot = Some(snapshot(None));
            view.vaults = vec![path.clone()];
            view
        });
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1000.), px(1000.)));
    visual.run_until_parked();
    let button = visual
        .debug_bounds("sync-share-vault-0")
        .expect("Share must be present on Mac as well as Linux");
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(*calls.lock().unwrap(), vec![path.clone()]);
    assert!(
        visual.debug_bounds("sync-share-vault-0").is_none(),
        "shared vault moves to the normal vault list"
    );
    root.read_with(visual, |root, cx| {
        let view = root.view().clone().downcast::<SyncSettings>().unwrap();
        assert!(view
            .read(cx)
            .snapshot
            .as_ref()
            .unwrap()
            .shared
            .contains(&path));
    });
}

#[gpui::test]
fn issue2752_failed_first_attempt_rechecks_and_clears_all_old_errors(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let calls = guided_worker(cx, vec![snapshot(None)]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            // No successful snapshot and no background serving owner: exactly
            // the Settings-first failure that previously never retried.
            view.error = Some("Sync could not finish this step".into());
            view.presentation.error_details =
                Some("Syncthing REST unavailable: Connection refused".into());
            view.presentation.details = true;
            let now = std::time::Instant::now();
            view.health.failed(now - Duration::from_secs(121));
            view.health.failed(now);
            view.schedule_refresh(cx);
            view
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    assert!(
        calls.lock().unwrap().is_empty(),
        "positive control: failed attempt is still displayed"
    );
    view.read_with(visual, |view, _| assert!(view.health.message().is_some()));
    visual.executor().advance_clock(Duration::from_secs(31));
    visual.run_until_parked();
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read"],
        "recovery must not need Try again"
    );
    view.read_with(visual, |view, _| {
        assert!(view.error.is_none());
        assert!(view.presentation.error_details.is_none());
        assert!(!view.presentation.details);
        assert!(view.health.message().is_none());
        assert!(view.snapshot.is_some());
    });
}

#[gpui::test]
fn sync_health_controller_error_does_not_override_healthy_runtime_and_recovery_clears_banner(
    cx: &mut TestAppContext,
) {
    cx.update(crate::test_init);
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let (root, visual) =
        cx.add_window_view(|window, cx| Root::new(cx.new(|cx| fixture(window, cx)), window, cx));
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    let output = |runtime_health, connection_error: Option<String>| {
        let mut overview = direct::Overview::default();
        overview.vaults.insert(
            PathBuf::from("/synthetic"),
            direct::VaultOverview {
                available: true,
                connected: true,
                state: "Up to date".into(),
                ..Default::default()
            },
        );
        Output {
            runtime_health,
            first_sync: Default::default(),
            overview,
            connection_error,
            diagnostic: Some("synthetic controller reconciliation error".into()),
            controller: controller.clone(),
            snapshot: snapshot(None),
            inspected: None,
            selected_destination: None,
            #[cfg(target_os = "linux")]
            runtimes: vec![],
            vaults: vec![],
        }
    };
    view.update(visual, |view, cx| {
        view.publish(
            output(Default::default(), Some("Replica needs review".into())),
            cx,
        );
        assert!(
            view.error.is_some(),
            "Settings keeps its actionable controller error"
        );
        assert!(
            view.health.message().is_none(),
            "healthy Sync must not become a red alarm"
        );
        view.publish(
            output(
                super::health::Runtime {
                    down: true,
                    unreachable: false,
                },
                None,
            ),
            cx,
        );
        assert!(
            view.health.message().is_some(),
            "control: helper down must still warn"
        );
        view.publish(output(Default::default(), None), cx);
        assert!(
            view.health.message().is_none(),
            "recovery clears the banner automatically"
        );
        assert!(view.error.is_none());
        assert!(view.presentation.error_details.is_none());
    });
}

/// #2490: Windows gets the Linux/Mac "wants to connect" OS notification. Test
/// builds deliver it through the same gpui system notification as Windows.
#[gpui::test]
fn issue2490_approval_notice_once_per_request_and_retracted_when_answered(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    cx.update(|cx| cx.set_app_identity("com.befeast.okilum", "Okilum"));
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let (root, visual) =
        cx.add_window_view(|window, cx| Root::new(cx.new(|cx| fixture(window, cx)), window, cx));
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    let pending = |request_id, incoming, name: &str| {
        Some(direct::Pending {
            request_id,
            incoming,
            name: name.into(),
            device_id: "A".repeat(63),
            fingerprint: "B".repeat(64),
        })
    };
    let output = |pending| Output {
        runtime_health: Default::default(),
        first_sync: Default::default(),
        overview: Default::default(),
        connection_error: None,
        diagnostic: None,
        controller: controller.clone(),
        snapshot: snapshot(pending),
        inspected: None,
        selected_destination: None,
        #[cfg(target_os = "linux")]
        runtimes: vec![],
        vaults: vec![],
    };
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    let tag = |id| super::presentation::approval_tag(id);

    // Outgoing requests wait on the other computer: nothing to approve here.
    view.update(visual, |view, cx| {
        view.publish(output(pending(first, false, "Desktop")), cx)
    });
    assert!(
        visual.shown_system_notifications().is_empty(),
        "an outgoing request must not ask this computer to approve"
    );

    view.update(visual, |view, cx| {
        view.publish(output(pending(first, true, "Laptop")), cx)
    });
    let shown = visual.shown_system_notifications();
    assert_eq!(shown.len(), 1, "incoming request notifies once");
    assert_eq!(shown[0].tag, tag(first));
    assert_eq!(shown[0].title.as_ref(), "Laptop wants to connect");
    assert_eq!(
        shown[0].body.as_ref(),
        "Open Okilum and check this computer's device ID before you approve or reject it. No files are shared before approval."
    );
    assert!(
        !shown[0].body.contains("approved"),
        "the notice only sends the user back to Okilum"
    );
    assert!(shown[0].actions.is_empty());

    // Background refreshes keep reporting the same request: no repeat.
    for _ in 0..3 {
        view.update(visual, |view, cx| {
            view.publish(output(pending(first, true, "Laptop")), cx)
        });
    }
    assert_eq!(visual.shown_system_notifications().len(), 1);
    assert!(visual.dismissed_system_notifications().is_empty());

    // A replacing request retracts the old notice and posts its own.
    view.update(visual, |view, cx| {
        view.publish(output(pending(second, true, "Tablet")), cx)
    });
    let shown = visual.shown_system_notifications();
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[1].tag, tag(second));
    assert_eq!(shown[1].title.as_ref(), "Tablet wants to connect");
    assert_eq!(visual.dismissed_system_notifications(), vec![tag(first)]);

    // Approved (or rejected, expired): the request is gone, so is the notice.
    view.update(visual, |view, cx| view.publish(output(None), cx));
    assert_eq!(
        visual.dismissed_system_notifications(),
        vec![tag(first), tag(second)]
    );
    view.update(visual, |view, cx| {
        view.publish(output(None), cx);
        assert!(view.presentation.notice.is_none());
    });
    assert_eq!(
        visual.dismissed_system_notifications().len(),
        2,
        "nothing left to retract"
    );
    assert_eq!(visual.shown_system_notifications().len(), 2);
    assert!(
        visual.delivered_system_notifications().is_empty(),
        "no approval request left in the notification center"
    );
}

/// Outcome the fake controller returns for the answered request.
#[derive(Clone, Copy)]
enum Answer {
    Approve,
    Reject,
    Expired,
}

/// #2490 review: the banner names the requester's device ID; Approve and
/// Reject send exactly that request id; any answer, including a stale request
/// the controller refuses as expired, retracts the OS notice.
fn issue2490_answer(cx: &mut TestAppContext, answer: Answer) {
    cx.update(sync_fixture_init);
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        reader_features::install(state.path(), cx);
        cx.set_global(reader_history::TestSessionDirectory(
            state.path().to_owned(),
        ));
        reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
        cx.set_app_identity("com.befeast.okilum", "Okilum");
    });
    let directory = tempfile::tempdir().unwrap();
    let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
    let request = uuid::Uuid::new_v4();
    let device = "ABCDEFG-HIJKLMN-OPQRSTU-VWXYZ23-4567ABC-DEFGHIJ-KLMNOPQ-RSTUVWX";
    let output = {
        let controller = controller.clone();
        move |snapshot| Output {
            runtime_health: Default::default(),
            first_sync: Default::default(),
            overview: Default::default(),
            connection_error: None,
            diagnostic: None,
            controller: controller.clone(),
            snapshot,
            inspected: None,
            selected_destination: None,
            #[cfg(target_os = "linux")]
            runtimes: vec![],
            vaults: vec![],
        }
    };
    let incoming = snapshot(Some(direct::Pending {
        request_id: request,
        incoming: true,
        name: "Laptop".into(),
        device_id: device.into(),
        fingerprint: "F".repeat(64),
    }));
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    cx.update({
        let calls = calls.clone();
        let output = output.clone();
        move |cx| {
            cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
                let call = match &operation {
                    Operation::Approve(id) => format!("approve {id}"),
                    Operation::Reject(id) => format!("reject {id}"),
                    _ => "other".into(),
                };
                calls.lock().unwrap().push(call);
                match answer {
                    Answer::Expired => anyhow::bail!("pairing request expired"),
                    Answer::Approve => {
                        let mut paired = snapshot(None);
                        paired.status = "Ready".into();
                        paired.peers.push(direct::Peer {
                            id: request,
                            name: "Laptop".into(),
                            device_id: device.into(),
                        });
                        Ok(output(paired))
                    }
                    Answer::Reject => Ok(output(snapshot(None))),
                }
            })))
        }
    });
    let (root, visual) =
        cx.add_window_view(|window, cx| Root::new(cx.new(|cx| fixture(window, cx)), window, cx));
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    view.update(visual, |view, cx| {
        view.presentation.wizard = None;
        view.publish(output(incoming.clone()), cx);
        let pending = view.snapshot.as_ref().unwrap().pending.as_ref().unwrap();
        assert_eq!(
            super::presentation::device_line(pending),
            format!("Device ID {device}"),
            "the full device ID, not a shortened or derived one"
        );
        assert!(super::presentation::approval_check(&pending.name)
            .contains("device ID shown on Laptop"));
    });
    draw_sync_fixture(visual);
    assert!(
        visual.debug_bounds("sync-approval-device").is_some(),
        "the banner shows the requester's device ID next to Approve"
    );
    assert_eq!(visual.shown_system_notifications().len(), 1);
    let button = match answer {
        Answer::Approve | Answer::Expired => "sync-approve-computer",
        Answer::Reject => "sync-reject-computer",
    };
    let target = visual.debug_bounds(button).unwrap();
    visual.simulate_click(target.center(), Modifiers::default());
    draw_sync_fixture(visual);
    let expected = match answer {
        Answer::Reject => format!("reject {request}"),
        _ => format!("approve {request}"),
    };
    assert_eq!(*calls.lock().unwrap(), vec![expected]);
    assert_eq!(
        visual.dismissed_system_notifications(),
        vec![super::presentation::approval_tag(request)],
        "the answered request's notice is retracted"
    );
    assert!(visual.delivered_system_notifications().is_empty());
    assert!(visual.debug_bounds("sync-approve-computer").is_none());
    assert!(visual.debug_bounds("sync-approval-device").is_none());
    view.update(visual, |view, _| {
        assert!(view.presentation.notice.is_none());
        let peers = &view.snapshot.as_ref().unwrap().peers;
        match answer {
            Answer::Approve => assert_eq!(peers[0].device_id, device),
            Answer::Reject | Answer::Expired => assert!(peers.is_empty()),
        }
        if matches!(answer, Answer::Expired) {
            assert!(view.error.is_some(), "a stale request reports why");
        }
    });
    // The same request reported again by a lagging refresh does not re-notify.
    view.update(visual, |view, cx| view.publish(output(incoming), cx));
    assert_eq!(visual.shown_system_notifications().len(), 1);
}

#[gpui::test]
fn issue2490_approve_sends_the_shown_request_and_retracts_the_notice(cx: &mut TestAppContext) {
    issue2490_answer(cx, Answer::Approve);
}

#[gpui::test]
fn issue2490_reject_sends_the_shown_request_and_retracts_the_notice(cx: &mut TestAppContext) {
    issue2490_answer(cx, Answer::Reject);
}

#[gpui::test]
fn issue2490_stale_request_refused_as_expired_retracts_the_notice(cx: &mut TestAppContext) {
    issue2490_answer(cx, Answer::Expired);
}

/// #2490 review: the requesting computer shows its own device ID while it
/// waits, the line the approving computer's banner repeats.
#[gpui::test]
fn issue2490_waiting_computer_shows_its_own_device_id(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let (_root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = Some(super::presentation::Step::Waiting);
            view.snapshot = Some(snapshot(Some(direct::Pending {
                request_id: uuid::Uuid::new_v4(),
                incoming: false,
                name: "Laptop".into(),
                device_id: "OWN-DEVICE".into(),
                fingerprint: "own-identity".into(),
            })));
            view
        });
        Root::new(view, window, cx)
    });
    draw_sync_fixture(visual);
    assert!(
        visual.debug_bounds("sync-cancel-request").is_some(),
        "positive control: waiting step rendered"
    );
    assert!(visual.debug_bounds("sync-waiting-device").is_some());
    assert!(visual.debug_bounds("sync-approval-device").is_none());
}

/// #1029, #1037: a portable Windows copy has no Sync helper. Settings → Sync
/// offers the installer and never opens a controller or pairing listener.
#[gpui::test]
fn issue1029_portable_settings_offer_the_installer_and_never_pair(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        reader_features::install(directory.path(), cx);
        cx.set_global(TestPortable);
        reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
    });
    let calls = guided_worker(cx, vec![snapshot(None)]);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| SyncSettings::new(window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.run_until_parked();
    assert_visible(visual, "sync-portable");
    assert_visible(visual, "sync-portable-install");
    assert!(
        visual.debug_bounds("sync-add-computer").is_none(),
        "the portable copy offers no pairing"
    );
    view.read_with(visual, |view, _| {
        assert!(view.controller.is_none() && !view.busy && view.error.is_none());
    });

    // A pairing link or the share menu lands here too: no wizard opens.
    view.update(visual, |view, cx| view.receive(cx));
    draw_sync_fixture(visual);
    assert!(visual.update(|window, cx| !window.has_active_dialog(cx)));
    assert_visible(visual, "sync-portable");
    let install = visual.debug_bounds("sync-portable-install").unwrap();
    visual.simulate_click(install.center(), Modifiers::default());
    assert_eq!(visual.opened_url().as_deref(), Some(super::INSTALLER_URL));
    assert!(
        calls.lock().unwrap().is_empty(),
        "no Sync operation ran: {:?}",
        calls.lock().unwrap()
    );

    // Positive control: the installed build opens pairing through the same worker.
    visual.update(|_, cx| {
        cx.remove_global::<TestPortable>();
    });
    view.update(visual, |view, cx| view.run(Operation::EnterPairing, cx));
    visual.run_until_parked();
    assert_eq!(*calls.lock().unwrap(), vec!["enter"]);
    draw_sync_fixture(visual);
    assert!(visual.debug_bounds("sync-portable").is_none());
    assert_visible(visual, "sync-add-computer");
}

/// #1029, #1037: the portable copy never serves Sync at app start, even when
/// the saved journal would start it in the installed build.
#[gpui::test]
fn issue1029_portable_build_never_serves_sync_at_start(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("direct");
    std::fs::create_dir(&state).unwrap();
    // An unreadable journal starts serving so the failure stays visible.
    std::fs::write(state.join("direct.json"), b"not a journal").unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let recorded = calls.clone();
    cx.update(|cx| {
        reader_features::install(directory.path(), cx);
        cx.set_global(TestSyncState(state.clone()));
        cx.set_global(TestWorker(std::sync::Arc::new(move |_| {
            *recorded.lock().unwrap() += 1;
            Err(anyhow::anyhow!("fixture Sync worker"))
        })));
        cx.set_global(TestPortable);
        // Turning Sync on serves paired computers in the installed build.
        reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
        serve_paired(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(reader_features::enabled(reader_features::Feature::Sync, cx));
        assert!(!cx.has_global::<BackgroundSync>(), "portable never serves");
    });
    assert_eq!(*calls.lock().unwrap(), 0);

    // Positive control: the same journal starts serving in the installed build.
    cx.update(|cx| {
        cx.remove_global::<TestPortable>();
        serve_paired(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert!(cx.has_global::<BackgroundSync>()));
    assert!(*calls.lock().unwrap() >= 1);
}

#[test]
fn issue3533_waiting_title_names_the_link_creator_not_an_address() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let controller = Controller::open(directory.path().join("direct"), vec![])?;
    let invitation =
        controller.begin_pairing_at("Studio", "127.0.0.1:0".parse()?, "127.0.0.1".parse()?)?;
    let link = invitation.offer_url.expect("a real pairing link");
    // Positive control: the link parses, so the address hint has a source.
    assert_eq!(direct::pairing_computer(&link)?, "127.0.0.1");
    let title = "Waiting for approval on the computer that created the link";
    let (parsed_title, parsed_help) = super::view::waiting_step_text("Laptop", &link);
    assert_eq!(parsed_title, title);
    assert!(
        parsed_help.contains("On that computer (127.0.0.1), approve “Laptop wants to connect”"),
        "{parsed_help}"
    );
    let (bare_title, bare_help) = super::view::waiting_step_text("Laptop", "");
    assert_eq!(bare_title, title);
    assert!(
        bare_help.contains("On that computer, approve “Laptop wants to connect”"),
        "{bare_help}"
    );
    Ok(())
}

/// Loopback Syncthing REST double for read-only inventory routes.
#[cfg(unix)]
fn issue3764_rest(folders: serde_json::Value) -> std::net::SocketAddr {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut line = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
            }
            let path = line.split_whitespace().nth(1).unwrap_or_default();
            let folder = path.strip_prefix("/rest/config/folders/");
            let reply = match path {
                "/rest/system/status" => Some(serde_json::json!({"myID":"local-device"})),
                "/rest/system/version" => Some(serde_json::json!({"version":"v2.1.6"})),
                "/rest/config" => Some(serde_json::json!({"folders": folders, "devices": []})),
                _ => folder.and_then(|id| {
                    folders
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|f| f["id"] == id)
                        .cloned()
                }),
            };
            let (status, body) = match reply {
                Some(value) => ("200 OK", value.to_string()),
                None => ("404 Not Found", String::new()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    address
}

/// #3764: with a read-only archive in the same Syncthing connection and an
/// unanswered pairing link, Share on a vault Syncthing already syncs opens
/// «Use your existing Sync connection» without an error banner. A background
/// refresh keeps that review open, and consent attaches the vault.
#[cfg(unix)]
#[gpui::test]
fn issue3764_share_on_synced_vault_next_to_archive_opens_existing_review(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    cx.update(sync_fixture_init);
    let features = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        reader_features::install(features.path(), cx);
        reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
    });
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let archive = base.join("archive-vault");
    let synced = base.join("synced-vault");
    for vault in [&archive, &synced] {
        std::fs::create_dir_all(vault.join(".stfolder")).unwrap();
    }
    std::fs::create_dir(archive.join(".okilum")).unwrap();
    std::fs::write(
        archive.join(".okilum/vault.json"),
        br#"{"version":1,"lifecycle":{"state":"archive","read_only":true}}"#,
    )
    .unwrap();
    let folder = |id: &str, path: &Path| {
        serde_json::json!({"id":id,"label":id,"path":path,"type":"sendreceive","paused":false,
            "devices":[{"deviceID":"local-device"}]})
    };
    let address = issue3764_rest(serde_json::json!([
        folder("archive-vault", &archive),
        folder("synced-vault", &synced),
    ]));
    let home = base.join("connection");
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = home.join("config.xml");
    std::fs::write(&config, format!(r#"<configuration><gui tls="false"><address>{address}</address><apikey>synthetic-fixture-key</apikey></gui></configuration>"#)).unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(home.join("cert.pem"), b"synthetic certificate").unwrap();
    let controller = Controller::open(base.join("direct"), vec![config]).unwrap();
    {
        let access = okilum_t3::NetworkAccess::new(true);
        let _scope = access.enter();
        let link = controller
            .begin_pairing_at(
                "This Mac",
                "127.0.0.1:0".parse().unwrap(),
                "127.0.0.1".parse().unwrap(),
            )
            .unwrap();
        assert!(link.offer_url.is_some(), "an unanswered pairing link");
    }
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let recorded = calls.clone();
    let worker = controller.clone();
    let vaults = vec![synced.clone()];
    cx.update(|cx| {
        cx.set_global(TestWorker(std::sync::Arc::new(move |operation| {
            // The macOS/Windows order of perform_scoped: route, then the action.
            let operation = super::route_existing_share(&worker, operation)?;
            let mut inspected = None;
            let mut connection_error = None;
            let snapshot = match operation {
                Operation::Read => {
                    recorded.lock().unwrap().push("read");
                    match worker.refresh() {
                        Ok(snapshot) => snapshot,
                        Err(error) => {
                            connection_error = Some(user_error(&error));
                            worker.snapshot()?
                        }
                    }
                }
                Operation::Inspect(path) => {
                    recorded.lock().unwrap().push("inspect");
                    inspected = Some(direct::inspect_existing(
                        &worker.configuration_paths()?,
                        &path,
                    )?);
                    worker.snapshot()?
                }
                Operation::Consent(vault) => {
                    recorded.lock().unwrap().push("consent");
                    worker.attach_existing(&vault, true)?;
                    worker.snapshot()?
                }
                other => panic!("unexpected operation {}", other.action_name()),
            };
            Ok(Output {
                runtime_health: Default::default(),
                overview: Default::default(),
                connection_error,
                diagnostic: None,
                controller: worker.clone(),
                snapshot,
                inspected,
                selected_destination: None,
                first_sync: Default::default(),
                #[cfg(target_os = "linux")]
                runtimes: vec![],
                vaults: vaults.clone(),
            })
        })));
    });
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation = Default::default();
            view
        });
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    visual.simulate_resize(size(px(1000.), px(900.)));
    view.update(visual, |view, cx| view.refresh_in_background(cx));
    visual.run_until_parked();
    assert_visible(visual, "sync-share-vault-0");
    assert!(
        visual.debug_bounds("sync-error").is_none(),
        "no error banner"
    );
    let share = visual.debug_bounds("sync-share-vault-0").unwrap();
    visual.simulate_click(share.center(), Modifiers::default());
    visual.run_until_parked();
    assert_visible(visual, "sync-consent-existing");
    view.read_with(visual, |view, _| {
        assert_eq!(
            view.presentation.wizard,
            Some(super::presentation::Step::Existing)
        );
        assert_eq!(view.inspected.as_ref().unwrap().path, synced);
        assert!(view.error.is_none(), "{:?}", view.error);
    });
    // The periodic refresh sees the unanswered link; the review stays open.
    view.update(visual, |view, cx| view.refresh_in_background(cx));
    visual.run_until_parked();
    assert_visible(visual, "sync-consent-existing");
    view.read_with(visual, |view, _| {
        assert_eq!(
            view.presentation.wizard,
            Some(super::presentation::Step::Existing)
        );
        assert!(view.snapshot.as_ref().unwrap().offer_url.is_some());
    });
    let consent = visual.debug_bounds("sync-consent-existing").unwrap();
    visual.simulate_click(consent.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["read", "inspect", "read", "consent"]
    );
    draw_sync_fixture(visual);
    assert!(visual.debug_bounds("sync-modal").is_none());
    assert!(visual.debug_bounds("sync-error").is_none());
    view.read_with(visual, |view, _| {
        let attached = &view.snapshot.as_ref().unwrap().attached;
        assert_eq!(attached.len(), 1);
        assert_eq!(attached[0].path, synced);
    });
    controller.shutdown();
}

/// Post-merge review of #3768: Settings opened before this computer had any
/// Sync connection keeps its controller. Once a connection exists, Share on a
/// vault Syncthing syncs routes to Inspect on that same controller, which must
/// see the discovered configuration instead of the empty one it opened with.
#[cfg(unix)]
#[test]
fn issue3764_reused_controller_adopts_discovered_connections() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let access = okilum_t3::NetworkAccess::new(true);
    let _scope = access.enter();
    let directory = tempfile::tempdir()?;
    let base = directory.path().canonicalize()?;
    let state = base.join("direct");
    let opened = super::open_or_reuse(None, &state, &[])?;
    assert!(opened.configuration_paths()?.is_empty());

    let vault = base.join("synced-vault");
    std::fs::create_dir_all(vault.join(".stfolder"))?;
    let address = issue3764_rest(
        serde_json::json!([{"id":"synced-vault","label":"synced-vault",
        "path":vault,"type":"sendreceive","paused":false,"devices":[{"deviceID":"local-device"}]}]),
    );
    let home = base.join("connection");
    std::fs::create_dir(&home)?;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
    let config = home.join("config.xml");
    std::fs::write(
        &config,
        format!(
            r#"<configuration><gui tls="false"><address>{address}</address><apikey>synthetic-fixture-key</apikey></gui></configuration>"#
        ),
    )?;
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600))?;
    std::fs::write(home.join("cert.pem"), b"synthetic certificate")?;
    let configs = vec![config];
    // Control: the empty inventory the controller opened with cannot inspect it.
    assert!(direct::inspect_existing(&opened.configuration_paths()?, &vault).is_err());

    let reused = super::open_or_reuse(Some(opened.clone()), &state, &configs)?;
    assert_eq!(
        opened.configuration_paths()?,
        configs,
        "the same controller adopts the connection"
    );
    let routed = super::route_existing_share(&reused, Operation::Share(vault.clone()))?;
    let Operation::Inspect(path) = routed else {
        panic!("Share on a synced vault opens the existing-vault review");
    };
    let inspected = direct::inspect_existing(&reused.configuration_paths()?, &path)?;
    assert_eq!(inspected.path, vault);

    // A controller with its own connections keeps them.
    let other = base.join("other/config.xml");
    super::open_or_reuse(Some(reused.clone()), &state, std::slice::from_ref(&other))?;
    assert_eq!(reused.configuration_paths()?, configs);
    reused.shutdown();
    Ok(())
}

#[test]
fn issue3764_unverifiable_lifecycle_error_names_the_lifecycle() {
    let message = user_error(
        &anyhow::anyhow!(
            "Vault writes are blocked because the lifecycle cannot be verified: /synthetic/shelf"
        )
        .context("refresh Sync"),
    );
    assert_eq!(
        message,
        "Sync leaves this vault unchanged because its lifecycle cannot be verified. Check .okilum/vault.json in the vault and its enclosing folders, then refresh."
    );
    assert!(
        !message.contains("/synthetic"),
        "no local path in the banner"
    );
}

/// Review of #3770: a folder name in the reported path never selects the
/// other lifecycle message. The refusals come from the real lifecycle check.
#[test]
fn issue3764_lifecycle_error_ignores_folder_names_in_the_path() -> anyhow::Result<()> {
    use okilum_write_authority::vault_descriptor::{Lifecycle, ARCHIVE_MARKER, DIRECTORY, FILE};
    let unverifiable = user_error(&anyhow::anyhow!(
        "Vault writes are blocked because the lifecycle cannot be verified: x"
    ));
    let archive = user_error(&anyhow::anyhow!("This vault is a read-only archive: x"));
    let directory = tempfile::tempdir()?;
    let named_archive = directory.path().join("read-only archive");
    std::fs::create_dir_all(named_archive.join(DIRECTORY))?;
    std::fs::write(named_archive.join(DIRECTORY).join(FILE), b"{not json")?;
    let error = Lifecycle::check_ancestors(&named_archive)
        .unwrap_err()
        .context("refresh Sync");
    assert_eq!(user_error(&error), unverifiable, "{error:#}");
    let named_unverifiable = directory.path().join("lifecycle cannot be verified");
    std::fs::create_dir(&named_unverifiable)?;
    std::fs::write(named_unverifiable.join(ARCHIVE_MARKER), b"")?;
    let error = Lifecycle::check_ancestors(&named_unverifiable)
        .unwrap_err()
        .context("refresh Sync");
    assert_eq!(user_error(&error), archive, "{error:#}");
    // Round 4: no whole-chain substring check outranks a lifecycle refusal.
    let disabled = user_error(&anyhow::anyhow!("Sync is disabled"));
    let named_disabled = directory.path().join("sync is disabled");
    for (marker, expected) in [(false, &unverifiable), (true, &archive)] {
        let vault = named_disabled.join(if marker { "archive" } else { "malformed" });
        std::fs::create_dir_all(vault.join(DIRECTORY))?;
        if marker {
            std::fs::write(vault.join(ARCHIVE_MARKER), b"")?;
        } else {
            std::fs::write(vault.join(DIRECTORY).join(FILE), b"{not json")?;
        }
        let error = Lifecycle::check_ancestors(&vault)
            .unwrap_err()
            .context("refresh Sync");
        assert_ne!(user_error(&error), disabled, "{error:#}");
        assert_eq!(&user_error(&error), expected, "{error:#}");
    }
    Ok(())
}

#[test]
fn issue3764_read_only_archive_error_names_the_archive() {
    let message = user_error(
        &anyhow::anyhow!("This vault is a read-only archive: /synthetic/archive-vault")
            .context("share vault /synthetic/archive-vault"),
    );
    assert_eq!(
        message,
        "This vault is a read-only archive and cannot be modified by Sync."
    );
}

#[cfg(unix)]
#[test]
fn issue3328_foreign_bundle_owner_surfaces_path_and_reason() {
    use okilum_sync_controller::sidecar::macos::bundle::{UntrustedBundleOwner, HELPER};

    let error = anyhow::Error::new(UntrustedBundleOwner {
        bundle_path: PathBuf::from("/Applications/Okilum.app"),
        entry_path: PathBuf::from("/Applications/Okilum.app"),
        owner_uid: 501,
        current_uid: 502,
    })
    .context("macOS Sync connection setup failed");
    let message = user_error(&error);
    assert_eq!(
        message,
        "Sync cannot use /Applications/Okilum.app because it is owned by another user. Make it root-owned for everyone, or install a copy owned by this account."
    );
    assert!(
        !message.contains("Install a signed beta"),
        "foreign owner must not generalize to signed-beta advice: {message}"
    );

    // Root-owned bundle with a foreign-owned helper inside it distinguishes the descendant entry.
    let helper_error = anyhow::Error::new(UntrustedBundleOwner {
        bundle_path: PathBuf::from("/Applications/Okilum.app"),
        entry_path: PathBuf::from("/Applications/Okilum.app").join(HELPER),
        owner_uid: 501,
        current_uid: 502,
    })
    .context("macOS Sync connection setup failed");
    assert_eq!(
        user_error(&helper_error),
        format!(
            "Sync cannot use /Applications/Okilum.app because {HELPER} inside it is owned by another user. Make the app bundle and its contents root-owned for everyone, or install a copy owned by this account."
        )
    );

    // A folder name in the install path never hijacks another substring branch.
    let tricky_path = PathBuf::from("/Users/admin/Sync is disabled/Okilum.app");
    let tricky_error = anyhow::Error::new(UntrustedBundleOwner {
        bundle_path: tricky_path.clone(),
        entry_path: tricky_path.clone(),
        owner_uid: 501,
        current_uid: 502,
    })
    .context("macOS Sync connection setup failed");
    assert_eq!(
        user_error(&tricky_error),
        format!(
            "Sync cannot use {} because it is owned by another user. Make it root-owned for everyone, or install a copy owned by this account.",
            tricky_path.display()
        )
    );

    // Negative controls: other bundle admission failures keep the signed-beta message.
    for other in [
        anyhow::anyhow!("bundle entry is writable by other users")
            .context("macOS Sync connection setup failed"),
        anyhow::anyhow!("code signing requirement failed")
            .context("macOS Sync connection setup failed"),
    ] {
        assert_eq!(
            user_error(&other),
            "A verified Sync runtime is not available in this build. Install a signed beta that includes Sync and try again."
        );
    }
}

#[gpui::test]
fn sync_settings_show_the_result_of_the_background_helper_check(cx: &mut TestAppContext) {
    cx.update(sync_fixture_init);
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| fixture(window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<SyncSettings>().unwrap()
    });
    view.update(visual, |view, cx| {
        view.presentation.wizard = None;
        cx.notify();
    });
    visual.run_until_parked();
    draw_sync_fixture(visual);
    assert!(visual.debug_bounds("sync-helper-notice").is_none());
    view.update(visual, |view, cx| {
        view.presentation.helper_notice = Some(super::presentation::HelperNotice {
            text: "The background Sync helper is from an earlier Okilum and was not restarted."
                .into(),
            attention: true,
            pending: true,
        });
        cx.notify();
    });
    visual.run_until_parked();
    draw_sync_fixture(visual);
    assert_visible(visual, "sync-helper-notice");
}

#[cfg(target_os = "linux")]
#[test]
fn hebrew_wrapping_leaves_room_for_the_computer_name_above_its_device_id() {
    let mut cx = TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("DejaVu Sans")),
    );
    cx.update(sync_fixture_init);
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut view = fixture(window, cx);
            view.presentation.wizard = None;
            view.snapshot = Some(snapshot(Some(direct::Pending {
                request_id: uuid::Uuid::new_v4(),
                incoming: true,
                name: "נמל קטן על החוף ומגדלור גבוה ".repeat(6),
                device_id: "device".into(),
                fingerprint: "identity".into(),
            })));
            view
        });
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(560.), px(900.)));
    visual.run_until_parked();
    draw_sync_fixture(visual);
    let banner = visual.debug_bounds("sync-approval-banner").unwrap();
    let device = visual.debug_bounds("sync-approval-device").unwrap();
    // 16 px padding, then at least three lines of the name before the ID.
    assert!(
        device.top() - banner.top() > px(80.),
        "{banner:?} {device:?}"
    );
    cx.quit();
}
