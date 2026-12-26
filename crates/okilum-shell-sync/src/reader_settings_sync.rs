// Shared desktop Sync settings. All controller IO runs off the GPUI thread.
use crate::prelude::*;
use epoch::{Epoch, Ticket};
use gpui_component::input::{Input, InputState};
use okilum_sync_controller::direct::{self, Controller, ExistingVault, Snapshot};
use std::time::Instant;

#[cfg(target_os = "linux")]
pub use linux_runtime::managed_service_directory;

#[cfg(target_os = "linux")]
type DaemonIdentityForNetwork = okilum_sync_controller::daemon::DaemonIdentity;

struct BackgroundSync(Entity<SyncSettings>);
impl Global for BackgroundSync {}

/// A failed background start (no network yet, say) tries again this often.
const SERVE_RETRY: Duration = Duration::from_secs(30);

/// #1029, #1037: the portable Windows ZIP ships no Sync helper and leaves no
/// background components behind, so Settings → Sync offers the installer.
pub(super) const INSTALLER_URL: &str =
    "https://updates.befeast.com/okilum/windows/stable/Setup.exe";

/// A portable Windows copy (no Velopack install) never opens Sync: no
/// controller, pairing listener or Sync state is created.
fn portable_build(cx: &App) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    return cx.has_global::<TestPortable>();
    #[cfg(not(any(test, feature = "test-support")))]
    {
        crate::hooks::is_portable_windows(cx)
    }
}
#[cfg(any(test, feature = "test-support"))]
struct TestPortable;
#[cfg(any(test, feature = "test-support"))]
impl Global for TestPortable {}

/// #2589: a running app answers paired computers (catalog, vault transfers,
/// approvals) for its whole run, not only after Settings → Sync was opened.
/// When Sync is on and the saved journal pairs this computer or attaches a
/// vault, the shared controller opens in the background. Settings reuses it,
/// so the app keeps one controller and one listener.
pub fn serve_paired(cx: &mut App) {
    #[cfg(not(any(test, feature = "test-support")))]
    serve_paired_from(state_location, cx);
    // Tests never read this computer's real Sync journal.
    #[cfg(any(test, feature = "test-support"))]
    if let Some(state) = cx.try_global::<TestSyncState>().map(|s| s.0.clone()) {
        serve_paired_from(move || Ok(state), cx);
    }
}
fn serve_paired_from(
    state: impl FnOnce() -> anyhow::Result<PathBuf> + Send + 'static,
    cx: &mut App,
) {
    if !reader_features::enabled(reader_features::Feature::Sync, cx) || portable_build(cx) {
        return;
    }
    let access = reader_features::access(reader_features::Feature::Sync, cx);
    let trace = reader_diagnostics::trace(cx);
    // Off the UI thread, and offline: reading the journal never starts Sync.
    let saved = cx.background_executor().spawn(async move {
        state().and_then(|state| {
            let paired = direct::has_paired_computers_or_vaults(&state)?;
            #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
            let paired = paired || health::managed_enabled();
            Ok(paired)
        })
    });
    cx.spawn(async move |cx| {
        let saved = saved.await;
        cx.update(|cx| {
            if !access.allowed() || !reader_features::enabled(reader_features::Feature::Sync, cx) {
                return;
            }
            match saved {
                Ok(true) => start_serving(cx),
                Ok(false) => {}
                Err(error) => {
                    if let Some(trace) = &trace {
                        trace.event("sync_action_failed", failure_details("serve", &error));
                    }
                    // A failed journal read must remain visible outside Settings.
                    start_serving(cx);
                }
            }
        });
    })
    .detach();
}
fn start_serving(cx: &mut App) {
    let view = match cx.try_global::<BackgroundSync>() {
        Some(background) => background.0.clone(),
        None => {
            let view = cx.new(|_| SyncSettings::idle());
            cx.set_global(BackgroundSync(view.clone()));
            view
        }
    };
    view.update(cx, |view, cx| {
        if view.controller.is_none() && !view.busy {
            view.serving = true;
            // Like `okilum sync serve`: a refresh restores the listener this
            // computer's pairs pin and reconciles transfers, without pairing.
            view.refresh_in_background(cx);
        }
    });
}
#[cfg(any(test, feature = "test-support"))]
struct TestSyncState(PathBuf);
#[cfg(any(test, feature = "test-support"))]
impl Global for TestSyncState {}

pub fn shared(window: &mut Window, cx: &mut App) -> Entity<SyncSettings> {
    if let Some(background) = cx.try_global::<BackgroundSync>() {
        let view = background.0.clone();
        view.update(cx, |view, cx| {
            // A background-served controller has no fields until Settings shows it.
            view.inputs(window, cx);
            if view.snapshot.is_none() && !view.busy {
                view.run(Operation::EnterPairing, cx);
            }
        });
        return view;
    }
    let view = cx.new(|cx| SyncSettings::new(window, cx));
    cx.set_global(BackgroundSync(view.clone()));
    view
}
/// Makes `controller` the running one, without a window or a refresh.
#[cfg(any(test, feature = "test-support"))]
pub fn install_controller(controller: Controller, cx: &mut App) {
    let mut settings = SyncSettings::idle();
    settings.controller = Some(controller);
    let view = cx.new(|_| settings);
    cx.set_global(BackgroundSync(view));
}
/// Reuse an already running controller; a conflict never starts Sync or
/// discovers credentials on the UI thread merely to decorate a notice.
pub fn active_controller(cx: &App) -> Option<Controller> {
    cx.try_global::<BackgroundSync>()?
        .0
        .read(cx)
        .controller
        .clone()
}
pub fn suspend(cx: &mut App) {
    if let Some(view) = cx.try_global::<BackgroundSync>().map(|s| s.0.clone()) {
        view.update(cx, |view, cx| {
            view.epoch.invalidate();
            view.lifetime.invalidate();
            if let Some(controller) = view.controller.take() {
                controller.shutdown();
            }
            #[cfg(unix)]
            control::app_released();
            view.snapshot = None;
            view.inspected = None;
            view.busy = false;
            view.refreshing = false;
            view.serving = false;
            view.error = None;
            view.health = Default::default();
            view.awaiting_open = None;
            view.queued = None;
            view.destination_error = None;
            view.presentation = Default::default();
            cx.notify();
        });
    }
}

/// Also sent by `okilum sync` to the process that owns Sync (#2589).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Remove(String),
    Retention(PathBuf, direct::RetentionDays),
    Read,
    #[cfg(target_os = "macos")]
    Restart,
    EnterPairing,
    #[cfg(target_os = "linux")]
    SelectConnection(PathBuf),
    /// Refresh the enrolled launcher and bundled runtime.
    #[cfg(target_os = "linux")]
    ReconcileManaged,
    /// Retire a legacy `setup.json` after an explicit confirmation.
    #[cfg(target_os = "linux")]
    MigrateLegacy,
    #[cfg(target_os = "linux")]
    Network(
        DaemonIdentityForNetwork,
        okilum_sync_controller::network_policy::Policy,
    ),
    Share(PathBuf),
    Begin(String),
    Redeem(String, String),
    Approve(uuid::Uuid),
    Reject(uuid::Uuid),
    Cancel,
    Catalog(uuid::Uuid),
    Inspect(PathBuf),
    Consent(Box<ExistingVault>),
    Attach(uuid::Uuid, String, PathBuf),
    AttachNew(uuid::Uuid, String, PathBuf),
    ReviewDestination(uuid::Uuid, String, PathBuf),
    RecoverFirstSync(uuid::Uuid),
    CancelFirstSync(uuid::Uuid),
}
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
struct TestWorker(std::sync::Arc<dyn Fn(Operation) -> anyhow::Result<Output> + Send + Sync>);
#[cfg(any(test, feature = "test-support"))]
impl Global for TestWorker {}

#[cfg(test)]
fn sync_fixture_init(cx: &mut App) {
    crate::test_init(cx);
    cx.set_reduce_motion(true);
}

// Draining executor tasks does not promise a frame: hitboxes and debug bounds
// come from draw, which the GPUI event-simulation API requires before input.
// First-sync fixtures compile on Windows too; keep this outside Unix-only tests.
#[cfg(any(test, feature = "test-support"))]
pub fn draw_sync_fixture(visual: &mut gpui::VisualTestContext) {
    // The wizard is a gpui-component Dialog whose slide-in is timed by the
    // wall clock, not the test executor. Test support redraws a dirty window
    // after every simulated input event, so on a slow runner the target can
    // move between mouse-down and mouse-up and the click is lost (#3069).
    // Fixtures that click into the mounted layer render its resting frame.
    assert!(
        visual.update(|_, cx| cx.reduce_motion()),
        "Sync UI fixtures must start through sync_fixture_init"
    );
    // SyncSettings can mount its wizard in Root while rendering. The first
    // draw publishes that layer; drain its notifications and draw the mounted
    // layer before consuming its hitboxes. Neither pass advances worker time.
    for _ in 0..2 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
}

struct Output {
    runtime_health: health::Runtime,
    first_sync: first_sync::Output,
    overview: direct::Overview,
    connection_error: Option<String>,
    diagnostic: Option<String>,
    controller: Controller,
    snapshot: Snapshot,
    inspected: Option<ExistingVault>,
    selected_destination: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    runtimes: Vec<linux_runtime::Choice>,
    vaults: Vec<PathBuf>,
}
pub struct SyncSettings {
    first_sync: first_sync::State,
    health: health::Health,
    presentation: presentation::Presentation,
    controller: Option<Controller>,
    snapshot: Option<Snapshot>,
    inspected: Option<ExistingVault>,
    #[cfg(target_os = "linux")]
    runtimes: Vec<linux_runtime::Choice>,
    vaults: Vec<PathBuf>,
    // Text fields need a window; the background service starts without one.
    name: Option<Entity<InputState>>,
    invitation: Option<Entity<InputState>>,
    selected_peer: Option<uuid::Uuid>,
    busy: bool,
    /// The worker in flight is a periodic refresh nobody asked for. It never
    /// locks controls; explicit actions wait in `queued` until it publishes (#3159).
    refreshing: bool,
    /// Started for paired computers rather than by Settings: retry failures.
    serving: bool,
    epoch: Epoch,
    lifetime: Epoch,
    error: Option<String>,
    awaiting_open: Option<PathBuf>,
    /// Explicit user intent that arrived while a worker was in flight.
    queued: Option<Operation>,
    destination_error: Option<(String, String)>,
    receiving: bool,
    scroll: ScrollHandle,
    #[cfg(target_os = "linux")]
    conflicts:
        std::collections::BTreeMap<PathBuf, Entity<crate::reader_sync_conflicts::InventoryView>>,
}
impl SyncSettings {
    fn confirm_remove_computer(
        &self,
        device: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked() {
            return;
        }
        let answer = reader_confirm::confirm(window,cx,"Remove computer from Sync?",reader_confirm::Body {
            intro: vec![format!("Stop sharing your vaults with {name} on these computers?")],
            items: vec![device.clone()],
            outro: vec!["The removed computer keeps its own files. Already copied files cannot be recalled. Other computers follow the removal when connected; unrelated Syncthing folders stay unchanged.".into()],
        },"Remove computer");
        let lifetime = self.lifetime.ticket();
        cx.spawn(async move |view, cx| {
            if answer.recv().await != Ok(true) {
                return;
            }
            let _ = view.update(cx, |view, cx| {
                if lifetime.is_current() {
                    view.run(Operation::Remove(device), cx);
                }
            });
        })
        .detach();
    }
    fn choose_retention(
        &mut self,
        path: PathBuf,
        days: direct::RetentionDays,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked() {
            return;
        }
        let Some(current) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .history_retention
                    .iter()
                    .find(|setting| setting.path == path)
            })
            .map(|setting| setting.days)
        else {
            return;
        };
        if days.days() >= current.days() {
            self.run(Operation::Retention(path, days), cx);
            return;
        }
        let answer = reader_confirm::confirm(window, cx, "Keep fewer previous Sync versions?", reader_confirm::Body {
            intro: vec![format!("Reduce history from {} to {} days on this computer? This removes {} days of history from the retention window.", current.days(), days.days(), current.days() - days.days())],
            items: vec![presentation::vault_path(&path)],
            outro: vec![format!("Syncthing will permanently delete previous versions older than {} days during cleanup. Increasing retention later cannot recover them.", days.days())],
        }, "Reduce history");
        let lifetime = self.lifetime.ticket();
        cx.spawn(async move |view, cx| {
            if answer.recv().await != Ok(true) {
                return;
            }
            let _ = view.update(cx, |view, cx| {
                // Consent belongs to this folder and displayed policy. A
                // refresh, disconnect or feature revocation cannot widen it.
                if lifetime.is_current()
                    && view.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot
                            .history_retention
                            .iter()
                            .any(|setting| setting.path == path && setting.days == current)
                    })
                {
                    view.run(Operation::Retention(path, days), cx);
                }
            });
        })
        .detach();
    }
    pub fn receive(&mut self, cx: &mut Context<Self>) {
        self.receiving = true;
        self.presentation.wizard = Some(presentation::Step::Paste);
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::idle();
        this.inputs(window, cx);
        this.run(Operation::EnterPairing, cx);
        this
    }
    fn idle() -> Self {
        Self {
            health: Default::default(),
            presentation: Default::default(),
            first_sync: Default::default(),
            #[cfg(target_os = "linux")]
            runtimes: vec![],
            vaults: vec![],
            controller: None,
            snapshot: None,
            inspected: None,
            name: None,
            invitation: None,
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
    /// The pairing fields, created on first use by a Settings window.
    fn inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Entity<InputState>) {
        let name = self
            .name
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder("This computer’s name");
                    input.set_value(default_computer_name(), window, cx);
                    input
                })
            })
            .clone();
        let invitation = self
            .invitation
            .get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder("Paste pairing URL"))
            })
            .clone();
        (name, invitation)
    }
    /// A user action is in flight. A periodic refresh never locks controls:
    /// on Windows it can take several seconds every 30 s (#3159).
    pub(super) fn locked(&self) -> bool {
        self.busy && !self.refreshing
    }
    /// Run an explicit action. During a periodic refresh it is queued, never dropped.
    fn run(&mut self, operation: Operation, cx: &mut Context<Self>) {
        self.dispatch(operation, false, cx);
    }
    /// The periodic or serving refresh. It keeps every control actionable.
    fn refresh_in_background(&mut self, cx: &mut Context<Self>) {
        self.dispatch(Operation::Read, true, cx);
    }
    fn dispatch(&mut self, operation: Operation, background: bool, cx: &mut Context<Self>) {
        if self.first_sync_applying(cx) {
            return;
        }
        if !reader_features::enabled(reader_features::Feature::Sync, cx) || portable_build(cx) {
            return;
        }
        if self.busy {
            // The click landed while a refresh owned the worker. Keep the
            // action until that refresh publishes; a plain re-check never
            // replaces an action that is already waiting.
            if self.refreshing
                && !background
                && (!matches!(operation, Operation::Read) || self.queued.is_none())
            {
                self.queued = Some(operation);
                cx.notify();
            }
            return;
        }
        let destination_vault = match &operation {
            Operation::ReviewDestination(_, vault, _) => Some(vault.clone()),
            Operation::Attach(_, vault, _) | Operation::AttachNew(_, vault, _) => {
                self.destination_error = None;
                Some(vault.clone())
            }
            _ => None,
        };
        let refresh = matches!(operation, Operation::Read);
        self.presentation.retry = Some(operation.clone());
        if !refresh {
            self.presentation.details = false;
            self.presentation.error_details = None;
        }
        if matches!(operation, Operation::Redeem(..)) {
            self.presentation.wizard = Some(presentation::Step::Waiting);
        }
        if matches!(operation, Operation::Attach(..) | Operation::AttachNew(..)) {
            self.presentation.wizard = Some(presentation::Step::Progress);
        }
        let action = operation.action_name();
        let trace = reader_diagnostics::trace(cx);
        if !refresh {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        let epoch = self.epoch.begin();
        self.busy = true;
        self.refreshing = background;
        self.error = None;
        if matches!(operation, Operation::Inspect(_) | Operation::Cancel) {
            self.inspected = None;
        }
        let controller = self.controller.clone();
        // Pairing reuses its controller without OS runtime inventory or executable
        // hashing. Folder health still needs fresh authenticated REST observations.
        let pairing_action = match &operation {
            Operation::Read | Operation::Approve(_) | Operation::Reject(_) | Operation::Cancel => {
                self.snapshot.as_ref().is_some_and(sync_pairing_in_progress)
            }
            Operation::Catalog(_) => true,
            _ => false,
        };
        let pairing_poll = if pairing_action {
            self.controller
                .as_ref()
                .zip(self.snapshot.as_ref())
                .map(|(controller, snapshot)| Output {
                    runtime_health: Default::default(),
                    overview: Default::default(),
                    connection_error: None,
                    diagnostic: None,
                    controller: controller.clone(),
                    snapshot: snapshot.clone(),
                    inspected: None,
                    selected_destination: None,
                    first_sync: first_sync::Output {
                        preview: None,
                        pending: self.first_sync.pending.clone(),
                    },
                    #[cfg(target_os = "linux")]
                    runtimes: self.runtimes.clone(),
                    vaults: self.vaults.clone(),
                })
        } else {
            None
        };

        #[cfg(any(test, feature = "test-support"))]
        let worker = cx.try_global::<TestWorker>().cloned();
        let access = reader_features::access(reader_features::Feature::Sync, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let worker_epoch = epoch.clone();
            okilum_t3::scope_network(access, async move {
                let result = cx
                    .background_executor()
                    .spawn(okilum_t3::scope_current_network(async move {
                        #[cfg(any(test, feature = "test-support"))]
                        if let Some(worker) = worker {
                            return worker_epoch.run(|| (worker.0)(operation))?;
                        }
                        if let Some(mut output) = pairing_poll {
                            #[cfg(all(
                                target_os = "macos",
                                not(any(test, feature = "test-support"))
                            ))]
                            {
                                output.runtime_health = health::runtime(&health::check_managed());
                            }
                            let guard = ControllerGuard {
                                ticket: worker_epoch,
                                controller: output.controller.clone(),
                            };
                            guard.check()?;
                            output.snapshot = match operation {
                                Operation::Approve(id) => output.controller.approve(id)?,
                                Operation::Reject(id) => output.controller.reject(id)?,
                                Operation::Cancel => output.controller.cancel()?,
                                Operation::Read => output.controller.refresh_pairing()?,
                                Operation::Catalog(peer) => {
                                    let catalog = output.controller.catalog(peer)?;
                                    let mut snapshot = output.controller.snapshot()?;
                                    snapshot.catalog = catalog;
                                    snapshot
                                }
                                _ => unreachable!(
                                    "only pairing journal actions use the pairing snapshot"
                                ),
                            };
                            // Cached wizard metadata is not fresh health evidence.
                            output.overview = output.controller.overview()?;
                            guard.check()?;
                            return Ok(output);
                        }
                        let result = perform_scoped(controller, operation, &worker_epoch);
                        // #2589: while the app owns Sync, `okilum sync` runs through it.
                        #[cfg(all(not(test), unix))]
                        if let Ok(output) = &result {
                            if worker_epoch.is_current() {
                                control::app_owns(&output.controller);
                            }
                        }
                        result
                    }))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if !epoch.is_current()
                        || !reader_features::enabled(reader_features::Feature::Sync, cx)
                    {
                        if let Ok(output) = result {
                            output.controller.shutdown();
                        }
                        return;
                    }
                    this.busy = false;
                    this.refreshing = false;
                    #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
                    {
                        this.presentation.helper_notice = health::helper_notice();
                    }
                    let succeeded = result.is_ok();
                    match result {
                        Ok(output) => {
                            if let Some((trace, details)) =
                                trace.as_ref().zip(refresh_failure_event(
                                    action,
                                    this.presentation.error_details.as_deref(),
                                    output.diagnostic.as_deref(),
                                ))
                            {
                                trace.event("sync_action_failed", details);
                            }
                            if action == "reject" {
                                this.presentation.wizard = None;
                            }
                            this.publish(output, cx);
                        }
                        Err(error) => {
                            // A controller/action error is not runtime-down evidence.
                            // Keep its diagnostic in Settings; only runtime/folder
                            // observations may change the main-window health alarm.
                            this.presentation.transfers.clear();
                            this.presentation.error_details = failure_details(action, &error)
                                ["error"]
                                .as_str()
                                .map(str::to_owned);
                            if let Some(trace) = &trace {
                                trace.event("sync_action_failed", failure_details(action, &error));
                            }
                            if !refresh {
                                this.awaiting_open = None;
                            }
                            // Do not echo invitation URLs, keys or remote errors into logs.
                            let message = error.to_string().to_lowercase();
                            if message.contains("expired")
                                || message.contains("reject")
                                || message.contains("cancel")
                            {
                                if message.contains("expired") {
                                    this.presentation.wizard = Some(presentation::Step::Expired);
                                } else {
                                    this.presentation.wizard = Some(presentation::Step::Paste);
                                }
                                if let Some(snapshot) = this.snapshot.as_mut() {
                                    snapshot.pending = None;
                                    snapshot.offer_url = None;
                                    snapshot.status = "Pairing did not complete".into();
                                }
                                #[cfg(any(windows, test))]
                                this.retract_approval_notice(None, cx);
                            }
                            let message = user_error(&error);
                            if let Some(vault) = destination_vault {
                                this.presentation.wizard = Some(presentation::Step::Vaults);
                                this.destination_error = Some((vault, message.clone()));
                            }
                            this.error = Some(message);
                        }
                    }
                    cx.notify();
                    cx.refresh_windows();
                    if let Some(operation) = this.queued.take() {
                        this.run(operation, cx);
                    } else if succeeded
                        && !this.has_first_sync_preview()
                        && !this.presentation.transfers.is_empty()
                    {
                        let operation = this.presentation.transfers.pop_front().unwrap();
                        this.start_destination(operation, cx);
                    } else {
                        this.schedule_refresh(cx);
                    }
                });
            })
            .await
        })
        .detach();
    }
    /// Answered, expired or replaced: no stale request stays in Action Center.
    #[cfg(any(windows, test))]
    fn retract_approval_notice(&mut self, current: Option<uuid::Uuid>, cx: &mut Context<Self>) {
        if let Some(shown) = self
            .presentation
            .notice
            .filter(|shown| current != Some(*shown))
        {
            cx.dismiss_system_notification(&presentation::approval_tag(shown))
                .detach();
            self.presentation.notice = None;
        }
    }
    fn publish(&mut self, output: Output, cx: &mut Context<Self>) {
        self.publish_first_sync(output.first_sync, cx);
        self.health
            .observe(&output.overview, output.runtime_health, Instant::now());
        if output.connection_error.is_none() {
            // A successful recheck replaces the failed attempt, including its
            // expanded diagnostic list. Never retain yesterday's REST errors.
            self.presentation.error_details = None;
            self.presentation.details = false;
            self.presentation.retry = None;
        } else if let Some(diagnostic) = output.diagnostic {
            self.presentation.error_details = Some(diagnostic);
        }
        self.presentation.overview = output.overview;
        let incoming = output.snapshot.pending.as_ref().filter(|p| p.incoming);
        #[cfg(any(windows, test))]
        self.retract_approval_notice(incoming.map(|p| p.request_id), cx);
        if let Some(pending) = incoming {
            if self.presentation.notified != Some(pending.request_id) {
                self.presentation.notified = Some(pending.request_id);
                #[cfg(any(windows, test))]
                {
                    cx.show_system_notification(presentation::approval_notification(
                        pending.request_id,
                        &pending.name,
                    ));
                    self.presentation.notice = Some(pending.request_id);
                }
                #[cfg(all(not(test), unix))]
                {
                    let name = pending.name.clone();
                    cx.background_executor()
                        .spawn(async move {
                            presentation::notify_approval(&name);
                        })
                        .detach();
                }
            }
        }
        // A pairing journal change never replaces a review someone opened from
        // this computer's own vault list (#3764).
        if self.presentation.wizard.is_some()
            && self.presentation.wizard != Some(presentation::Step::Computer)
            && self.presentation.wizard != Some(presentation::Step::Existing)
        {
            if output.snapshot.offer_url.is_some() && output.snapshot.pending.is_none() {
                self.presentation.wizard = Some(presentation::Step::Link);
            } else if output
                .snapshot
                .pending
                .as_ref()
                .is_some_and(|p| !p.incoming)
            {
                self.presentation.wizard = Some(presentation::Step::Waiting);
            } else if self.presentation.wizard == Some(presentation::Step::Link)
                && self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.peers.len() < output.snapshot.peers.len())
            {
                self.presentation.wizard = None;
            } else if !output.snapshot.catalog.is_empty()
                && self.presentation.wizard == Some(presentation::Step::Waiting)
            {
                // A catalog retained from an earlier pairing must not replace
                // the step where someone is adding another computer.
                self.presentation.wizard = Some(presentation::Step::Vaults);
            } else if self.presentation.wizard == Some(presentation::Step::Link)
                && output.snapshot.pending.is_none()
                && self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.offer_url.is_some())
                && self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.peers.len() == output.snapshot.peers.len())
            {
                self.presentation.wizard = Some(presentation::Step::Expired);
            }
        }
        self.error = output.connection_error;
        // Refreshes must not pull someone away while they read an unchanged step.
        let changed = self.snapshot.as_ref().is_none_or(|old| {
            old.status != output.snapshot.status
                || old.pending.as_ref().map(|p| (p.request_id, p.incoming))
                    != output
                        .snapshot
                        .pending
                        .as_ref()
                        .map(|p| (p.request_id, p.incoming))
                || old.offer_url != output.snapshot.offer_url
                || old.peers.iter().map(|p| p.id).collect::<Vec<_>>()
                    != output
                        .snapshot
                        .peers
                        .iter()
                        .map(|p| p.id)
                        .collect::<Vec<_>>()
                || old.catalog != output.snapshot.catalog
        });
        if changed {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        #[cfg(target_os = "linux")]
        {
            self.runtimes = output.runtimes;
        }
        self.vaults = output.vaults;
        crate::hooks::remember_sync_vault_names(
            output
                .snapshot
                .attached
                .iter()
                .map(|v| (v.path.clone(), v.label.clone()))
                .collect(),
            cx,
        );
        self.controller = Some(output.controller);
        if let Some(path) = output.selected_destination {
            self.awaiting_open = Some(path);
        }
        if self.selected_peer.is_none()
            && !output.snapshot.catalog.is_empty()
            && output.snapshot.peers.len() == 1
        {
            self.selected_peer = Some(output.snapshot.peers[0].id);
        }
        if self.awaiting_open.as_ref().is_some_and(|path| {
            !output.snapshot.preparing && output.snapshot.attached.iter().any(|v| &v.path == path)
        }) {
            if let Ok(directory) = reader_history::state_directory() {
                let path = self.awaiting_open.take().unwrap();
                crate::hooks::open_vault_in_new_window(path, directory, cx);
            }
        }
        self.snapshot = Some(output.snapshot);
        // Approval banners can be visible in other Reader/Settings windows.
        cx.refresh_windows();
        if let Some(inspected) = output.inspected {
            self.inspected = Some(inspected);
            self.presentation.wizard = Some(presentation::Step::Existing);
        }
    }
    fn schedule_refresh(&self, cx: &mut Context<Self>) {
        let interval = match &self.snapshot {
            Some(snapshot) => sync_refresh_interval(snapshot).or_else(|| {
                (self.serving || self.error.is_some() || !snapshot.attached.is_empty())
                    .then_some(SERVE_RETRY)
            }),
            None => (self.serving || self.error.is_some()).then_some(SERVE_RETRY),
        };
        let Some(interval) = interval else {
            return;
        };
        let epoch = self.epoch.ticket();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(interval).await;
            let _ = this.update(cx, |this, cx| {
                if epoch.is_current() && !this.busy {
                    this.refresh_in_background(cx);
                }
            });
        })
        .detach();
    }
    fn start_pairing(&mut self, redeem: bool, cx: &mut Context<Self>) {
        self.receiving = redeem;
        let name = input_text(&self.name, cx);
        if direct::validate_name(&name).is_err() {
            self.error = Some(
                "Give this computer a name of up to 100 bytes without control characters.".into(),
            );
            cx.notify();
            return;
        }
        if redeem {
            let invitation = input_text(&self.invitation, cx);
            if invitation.is_empty() {
                self.error = Some("Paste the pairing URL from your other computer.".into());
                cx.notify();
                return;
            }
            if let Err(error) = direct::validate_pairing_input(&invitation, &name) {
                if error.to_string().to_lowercase().contains("expired") {
                    self.presentation.wizard = Some(presentation::Step::Expired);
                }
                self.error = Some(user_error(&error));
                cx.notify();
                return;
            }
            self.run(Operation::Redeem(invitation, name), cx);
        } else {
            self.run(Operation::Begin(name), cx);
        }
    }
    fn choose_vault_folder(
        &mut self,
        peer: uuid::Uuid,
        vault: String,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        // A directory picker can select an existing folder or create one through
        // its native New Folder action. A save-file dialog cannot select folders.
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("Use folder for {label}").into()),
        });
        let epoch = self.lifetime.ticket();
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |this, cx| {
                if !epoch.is_current()
                    || !reader_features::enabled(reader_features::Feature::Sync, cx)
                {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => {
                        let path = paths.into_iter().next().unwrap();
                        let operation = if path.exists() {
                            Operation::Attach(peer, vault, path)
                        } else {
                            Operation::AttachNew(peer, vault, path)
                        };
                        this.accept_destination(operation, cx);
                    }
                    Ok(Ok(_)) => { this.presentation.picking_vault=false; }
                    _ => {
                        this.presentation.picking_vault=false;
                        let message = "The folder dialog could not return a local folder. Choose the folder again.".to_string();
                        this.destination_error = Some((vault, message.clone()));
                        this.error = Some(message);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
    fn accept_destination(&mut self, operation: Operation, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.presentation.picking_vault) {
            if let Operation::Attach(_, ref vault, _) | Operation::AttachNew(_, ref vault, _) =
                operation
            {
                self.presentation
                    .destinations
                    .insert(vault.clone(), operation);
                cx.notify();
                return;
            }
        }
        // A periodic refresh may still own the worker when the native picker
        // answers. Keep explicit user intent until that worker publishes.
        if self.busy {
            self.queued = Some(operation);
        } else {
            self.run(operation, cx);
        }
    }
    fn choose_folder(&mut self, remote: Option<(uuid::Uuid, String)>, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                if remote.is_some() {
                    "Choose a local folder for this vault"
                } else {
                    "Choose an existing synced vault"
                }
                .into(),
            ),
        });
        let epoch = self.lifetime.ticket();
        cx.spawn(async move |this, cx| {
            let path = picker
                .await
                .ok()
                .and_then(|result| result.ok())
                .flatten()
                .and_then(|paths| paths.into_iter().next());
            let _ = this.update(cx, |this, cx| {
                if !epoch.is_current() {
                    return;
                }
                if let Some(path) = path {
                    this.accept_destination(
                        match remote {
                            Some((peer, vault)) => Operation::Attach(peer, vault, path),
                            None => Operation::Inspect(path),
                        },
                        cx,
                    );
                } else {
                    this.presentation.picking_vault = false;
                }
            });
        })
        .detach();
    }
}
fn input_text(input: &Option<Entity<InputState>>, cx: &App) -> String {
    input
        .as_ref()
        .map(|input| input.read(cx).value().trim().to_string())
        .unwrap_or_default()
}
fn destination_name(label: &str) -> String {
    let name: String = label
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .take(100)
        .collect();
    let name = name.trim().trim_matches('.').trim();
    if name.is_empty() {
        "Notes".into()
    } else {
        name.into()
    }
}
fn default_computer_name() -> String {
    sysinfo::System::host_name()
        .filter(|name| direct::validate_name(name).is_ok())
        .unwrap_or_else(|| "This computer".into())
}
fn sync_pairing_in_progress(snapshot: &Snapshot) -> bool {
    snapshot.offer_url.is_some() || snapshot.pending.is_some()
}
fn sync_refresh_interval(snapshot: &Snapshot) -> Option<Duration> {
    if sync_pairing_in_progress(snapshot) {
        Some(Duration::from_secs(1))
    } else if snapshot.preparing || snapshot.pending_removals > 0 {
        Some(Duration::from_secs(2))
    } else if !snapshot.peers.is_empty() {
        Some(Duration::from_secs(30))
    } else {
        None
    }
}
fn locations() -> anyhow::Result<(PathBuf, Vec<PathBuf>)> {
    #[cfg(target_os = "macos")]
    if okilum_sync_controller::sidecar::macos::isolation::selected()?.is_none() {
        if let Some(profile) = reader_history::isolated_state_directory() {
            // Explicit profiles are isolated from the account helper and all live
            // configuration paths. Their own external connection is read-only here.
            let config = profile.join("sync/config/config.xml");
            let configs = config.try_exists()?.then_some(config).into_iter().collect();
            return Ok((state_location()?, configs));
        }
    }
    let configs = direct::configuration_paths()?;
    #[cfg(target_os = "macos")]
    let configs = {
        // Offline inventory only. A saved managed config is still authenticated
        // by the controller's ordinary inspection; rediscovery never bootstraps.
        let mut configs = configs;
        if let Some(managed) =
            okilum_sync_controller::sidecar::discovery::managed_configuration_path(
                &okilum_sync_controller::sidecar::macos::active_state_directory()?,
            )?
        {
            if !configs.contains(&managed) {
                configs.push(managed);
            }
        }
        configs
    };
    Ok((state_location()?, configs))
}
/// This computer's direct journal folder.
fn state_location() -> anyhow::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    if okilum_sync_controller::sidecar::macos::isolation::selected()?.is_none() {
        if let Some(profile) = reader_history::isolated_state_directory() {
            let sync = profile.join("sync");
            ensure_private_sync_directory(&sync)?;
            return Ok(sync.join("direct"));
        }
    }
    #[cfg(target_os = "linux")]
    let state = linux_runtime::state_path(&reader_history::state_directory()?)?;
    #[cfg(target_os = "macos")]
    let state =
        mac_direct_state(&okilum_sync_controller::sidecar::macos::active_state_directory()?)?;
    #[cfg(windows)]
    let state = {
        let managed =
            okilum_sync_controller::sidecar::windows::bootstrap::active_state_directory()?;
        let parent = managed
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Sync state parent unavailable"))?;
        std::fs::create_dir_all(parent)?;
        parent.join("SyncDirect")
    };
    Ok(state)
}
#[cfg(unix)]
fn ensure_private_sync_directory(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        Err(error) => return Err(error.into()),
    }
    let mut metadata = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == rustix::process::geteuid().as_raw(),
        "private Sync state parent required"
    );
    // The app's own state folder is normally created 0755 by the platform; an
    // owner-held real directory is tightened instead of blocking Sync (#2589).
    if metadata.mode() & 0o077 != 0 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        metadata = std::fs::symlink_metadata(path)?;
    }
    anyhow::ensure!(
        metadata.mode() & 0o077 == 0,
        "private Sync state parent required"
    );
    Ok(())
}
#[cfg(any(target_os = "macos", all(test, unix)))]
fn mac_direct_state(managed: &Path) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;
    let parent = managed.parent().context("Sync state parent unavailable")?;
    ensure_private_sync_directory(parent)?;
    Ok(parent.join("SyncDirect"))
}
// A worker can open a controller after suspend has taken the view's old handle.
// Revoke every clone of that late controller when its worker exits stale.
struct ControllerGuard {
    ticket: Ticket,
    controller: Controller,
}
impl ControllerGuard {
    fn check(&self) -> anyhow::Result<()> {
        self.ticket.check()?;
        Ok(())
    }
}
impl Drop for ControllerGuard {
    fn drop(&mut self) {
        if !self.ticket.is_current() {
            self.controller.shutdown();
        }
    }
}
#[cfg(test)]
fn perform(controller: Option<Controller>, operation: Operation) -> anyhow::Result<Output> {
    perform_scoped(controller, operation, &Epoch::default().ticket())
}
fn perform_scoped(
    controller: Option<Controller>,
    operation: Operation,
    ticket: &Ticket,
) -> anyhow::Result<Output> {
    let _serial = admitted_actions()?;
    let result = perform_with_locations(controller, operation, ticket, locations);
    #[cfg(target_os = "macos")]
    let result = result.map_err(with_helper_failure);
    result
}
#[cfg(target_os = "macos")]
fn with_helper_failure(error: anyhow::Error) -> anyhow::Error {
    let diagnostic = (|| -> anyhow::Result<Option<String>> {
        if reader_history::isolated_state_directory().is_some() {
            return Ok(None);
        }
        let state = okilum_sync_controller::sidecar::macos::account_state_directory()?;
        okilum_sync_controller::sidecar::store::UnixStore::open_existing(&state)?
            .read_supervisor_failure()
    })()
    .ok()
    .flatten()
    .filter(|text| !text.is_empty());
    match diagnostic {
        Some(text) => error.context(format!("Sync helper: {text}")),
        None => error,
    }
}

/// One Sync action at a time per process: Settings, `okilum sync serve` and the
/// commands other processes forward to this one share a controller (#2589).
static ACTIONS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Whether Sync actions may run at all. Uninstall (#588) closes it before the
/// helper stops and reopens it only when the uninstall is refused, so actions
/// queued on the action lock during the stop are refused once they get it.
pub struct Admission(std::sync::atomic::AtomicBool);
impl Admission {
    const fn open() -> Self {
        Self(std::sync::atomic::AtomicBool::new(false))
    }
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn close(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(windows)]
    pub fn try_close(&self) -> bool {
        !self.0.swap(true, std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub fn reopen(&self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    /// The action lock, checked after it is held: no discovery or bootstrap
    /// runs for an action that waited behind a closing uninstall.
    fn admit<'a>(
        &self,
        actions: &'a std::sync::Mutex<()>,
    ) -> anyhow::Result<std::sync::MutexGuard<'a, ()>> {
        let guard = actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        anyhow::ensure!(
            !self.0.load(std::sync::atomic::Ordering::SeqCst),
            "Okilum is being uninstalled; Sync actions are closed"
        );
        Ok(guard)
    }
}
pub static ADMISSION: Admission = Admission::open();

/// Uninstall only: the action lock regardless of admission, held across the
/// helper's stop and the purge (#588).
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub fn serial_actions() -> std::sync::MutexGuard<'static, ()> {
    ACTIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
/// Every Sync action: Settings, background serving, forwarded commands.
fn admitted_actions() -> anyhow::Result<std::sync::MutexGuard<'static, ()>> {
    ADMISSION.admit(&ACTIONS)
}

#[cfg(test)]
mod admission_tests {
    use super::Admission;
    use std::sync::{mpsc, Mutex};

    #[test]
    fn a_closed_gate_refuses_actions_queued_behind_the_uninstall() {
        let actions = Mutex::new(());
        let gate = Admission::open();
        gate.close();
        // The uninstall holds the lock across the stop and the purge.
        let held = actions.lock().unwrap();
        let (queued, waiting) = mpsc::channel();
        std::thread::scope(|scope| {
            let action = scope.spawn(|| {
                queued.send(()).unwrap();
                gate.admit(&actions).map(drop).is_ok()
            });
            waiting.recv().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(held);
            assert!(
                !action.join().unwrap(),
                "an action queued during the stop must not run after it"
            );
        });
        assert!(gate.admit(&actions).is_err(), "new actions stay refused");
        // A refused uninstall reopens the gate: the same action runs.
        gate.reopen();
        assert!(gate.admit(&actions).is_ok());
    }
}
fn refresh_settings_snapshot(
    controller: &Controller,
    first_sync_recovery_read: bool,
    refresh_problem: &mut Option<anyhow::Error>,
) -> anyhow::Result<Snapshot> {
    let observed = if first_sync_recovery_read {
        controller.refresh_pairing()
    } else {
        controller.refresh()
    };
    match observed {
        Ok(snapshot) => Ok(snapshot),
        Err(error) => {
            #[cfg(target_os = "macos")]
            let error = with_helper_failure(error);
            *refresh_problem = Some(error);
            controller.snapshot()
        }
    }
}
/// Open the journal, or reuse the open controller. One opened before this
/// computer had any Sync connection keeps that empty inventory; it adopts the
/// connections found now, as a fresh open would, so Share on a synced vault
/// inspects the real configuration instead of none (#3764).
fn open_or_reuse(
    controller: Option<Controller>,
    state: &Path,
    configs: &[PathBuf],
) -> anyhow::Result<Controller> {
    let Some(controller) = controller else {
        return Controller::open(state.to_owned(), configs.to_vec());
    };
    if !configs.is_empty() && controller.configuration_paths()?.is_empty() {
        controller.set_configurations(configs.to_vec())?;
    }
    Ok(controller)
}
fn perform_with_locations(
    controller: Option<Controller>,
    operation: Operation,
    ticket: &Ticket,
    resolve: impl FnOnce() -> anyhow::Result<(PathBuf, Vec<PathBuf>)>,
) -> anyhow::Result<Output> {
    use anyhow::Context as _;
    ticket.run(|| {
        anyhow::ensure!(
            okilum_t3::NetworkAccess::current().allowed(),
            "Sync is disabled"
        );
        // Validate before filesystem discovery and macOS runtime bootstrap.
        match &operation {
            Operation::Begin(name) => direct::validate_name(name)?,
            Operation::Redeem(url, name) => direct::validate_pairing_input(url, name)?,
            _ => {}
        }
        let (state, configs) = resolve().context("resolve local Sync state and connections")?;
        // The old desktop stored service enrollment alongside `direct`, not
        // inside it. Do not bootstrap a second daemon over that saved setup.
        // Migration is a separate confirmed action; every other operation stays
        // blocked while the record is active.
        #[cfg(target_os = "linux")]
        {
            if matches!(&operation, Operation::MigrateLegacy) {
                legacy::migrate(&state, true)?;
            } else {
                legacy::check(&state)?;
            }
            if matches!(&operation, Operation::ReconcileManaged) {
                let installed = linux_runtime::managed_installed(&state)?;
                linux_runtime::reconcile_when_installed(installed, None, || {
                    linux_runtime::reconcile_installed(&state, || Ok(ticket.check()?))
                })?;
            }
        }
        #[cfg(target_os = "linux")]
        let operation = match operation {
            Operation::ReconcileManaged | Operation::MigrateLegacy => Operation::Read,
            other => other,
        };
        #[cfg(target_os = "linux")]
        let complete_configs = configs.clone();
        #[cfg(target_os = "linux")]
        let mut runtime = match linux_runtime::inspect(&state, &configs) {
            Ok(runtime) => runtime,
            Err(error) if linux_runtime::offer_runtime_repair(&state, &error)? => {
                return Err(linux_runtime::UnreachableManaged.into());
            }
            Err(error) => return Err(error),
        };
        #[cfg(target_os = "linux")]
        let operation = linux_runtime::route_share(operation, &runtime)?;
        #[cfg(target_os = "linux")]
        let configs = runtime.configs.clone();
        ticket.check()?;
        let controller = open_or_reuse(controller, &state, &configs)?;
        let guard = ControllerGuard {
            ticket: ticket.clone(),
            controller: controller.clone(),
        };
        guard.check()?;
        #[cfg(target_os = "macos")]
        let stop_finished =
            matches!(operation, Operation::Restart) && health::repair_or_restart(&controller)?;
        #[cfg(any(target_os = "macos", windows))]
        let operation = route_existing_share(&controller, operation)?;
        #[cfg(any(target_os = "macos", windows))]
        prepare_native_runtime(&controller, &operation, connect_managed_runtime)?;
        let first_sync_recovery_read =
            matches!(&operation, Operation::Read | Operation::EnterPairing)
                && !controller.pending_first_sync()?.is_empty();
        guard.check()?;
        #[cfg(target_os = "linux")]
        {
            if matches!(
                &operation,
                Operation::EnterPairing
                    | Operation::Begin(_)
                    | Operation::Redeem(_, _)
                    | Operation::Share(_)
            ) {
                // Pairing is explicit Sync consent. Reuse the bootstrap's complete
                // inventory and packaged-runtime guards, including its final rescan.
                runtime = linux_runtime::prepare_for_pairing(runtime, || {
                    guard.check()?;
                    linux_runtime::prepare_managed(&state, &complete_configs, || guard.check())?;
                    guard.check()?;
                    linux_runtime::inspect(&state, &complete_configs)
                })?;
            }
            if let Operation::SelectConnection(path) = &operation {
                linux_runtime::select(
                    &state,
                    &mut runtime,
                    path,
                    &controller.snapshot()?,
                    &controller,
                )?;
            }
            if matches!(
                &operation,
                Operation::Begin(_)
                    | Operation::Redeem(_, _)
                    | Operation::Attach(_, _, _)
                    | Operation::AttachNew(_, _, _)
                    | Operation::ReviewDestination(_, _, _)
                    | Operation::Share(_)
            ) {
                runtime.inventory.folders()?;
                anyhow::ensure!(
                    runtime.choices.iter().filter(|c| c.selected).count() == 1,
                    "Choose a Sync connection before pairing"
                );
            }
            if let Operation::Share(path) = &operation {
                linux_runtime::check_destination(&runtime, path)?;
            }
            if let Operation::Attach(_, _, path)
            | Operation::AttachNew(_, _, path)
            | Operation::ReviewDestination(_, _, path) = &operation
            {
                // Check other runtimes before creating even an empty directory.
                linux_runtime::check_destination(&runtime, path)?;
            }
            if let Operation::AttachNew(_, _, path) = &operation {
                guard.check()?;
                destination::prepare(path)?;
            }
            if let Some(selected) = runtime.choices.iter().find(|c| c.selected) {
                let requested = if let Operation::Network(expected, policy) = &operation {
                    anyhow::ensure!(
                        selected.managed && selected.identity == *expected,
                        "network policy selected managed identity changed"
                    );
                    Some(*policy)
                } else {
                    None
                };
                if selected.managed {
                    guard.check()?;
                    if !first_sync_recovery_read {
                        okilum_sync_controller::network_policy::reconcile(
                            &state.parent().unwrap().join("managed/prepared"),
                            &selected.identity,
                            requested,
                        )?;
                    }
                } else {
                    anyhow::ensure!(
                        requested.is_none(),
                        "network policy external runtime is read-only"
                    );
                }
            } else {
                anyhow::ensure!(
                    !matches!(&operation, Operation::Network(..)),
                    "network policy choose a Sync connection first"
                );
            }
            controller.set_configurations(runtime.configs.clone())?;
        }
        #[cfg(any(target_os = "macos", windows))]
        if let Operation::AttachNew(_, _, path) = &operation {
            guard.check()?;
            destination::prepare(path)?;
        }
        let selected_destination = match &operation {
            Operation::ReviewDestination(_, _, path) => Some(path.canonicalize()?),
            Operation::Attach(_, _, path) | Operation::AttachNew(_, _, path) => {
                Some(path.canonicalize()?)
            }
            _ => None,
        };
        let mut selected_destination = selected_destination;
        #[cfg(target_os = "linux")]
        let refresh_inventory_after_action = !matches!(
            &operation,
            Operation::EnterPairing
                | Operation::Begin(_)
                | Operation::Redeem(_, _)
                | Operation::Approve(_)
                | Operation::Reject(_)
                | Operation::Cancel
                | Operation::Catalog(_)
        );
        let mut inspected = None;
        let mut first_sync = first_sync::Output::default();
        let mut refresh_problem = None;
        #[cfg(all(target_os = "macos", not(test)))]
        let managed = health::check_managed();
        #[cfg(all(target_os = "macos", not(test)))]
        let runtime_health = health::runtime(&managed);
        #[cfg(not(all(target_os = "macos", not(test))))]
        let runtime_health = health::Runtime::default();
        let snapshot = match operation {
            Operation::ReviewDestination(peer, vault, path) => {
                if std::fs::read_dir(&path)?.next().transpose()?.is_some() {
                    selected_destination = None;
                    let preview = controller.preview_remote_vault(peer, &vault, &path)?;
                    let plan = preview.plan().clone();
                    let backend = controller.first_sync_backend(preview);
                    first_sync.preview = Some(first_sync::Prepared {
                        plan,
                        backend,
                        path,
                    });
                    controller.snapshot()?
                } else {
                    controller.attach(peer, &vault, &path)?
                }
            }
            Operation::RecoverFirstSync(operation) => {
                controller.recover_first_sync(operation)?;
                controller.refresh()?
            }
            Operation::CancelFirstSync(operation) => {
                controller.cancel_first_sync(operation)?;
                controller.refresh()?
            }
            Operation::Remove(device) => controller.remove_computer(&device)?,
            Operation::Retention(path, days) => controller.set_history_retention(&path, days)?,
            #[cfg(target_os = "macos")]
            Operation::Restart if stop_finished => controller.snapshot()?,
            #[cfg(target_os = "macos")]
            Operation::Restart => controller.refresh()?,
            // Repair already ran. The snapshot is the same read as Settings refresh.
            #[cfg(target_os = "linux")]
            Operation::Read
            | Operation::EnterPairing
            | Operation::ReconcileManaged
            | Operation::MigrateLegacy => refresh_settings_snapshot(
                &controller,
                first_sync_recovery_read,
                &mut refresh_problem,
            )?,
            #[cfg(not(target_os = "linux"))]
            Operation::Read | Operation::EnterPairing => refresh_settings_snapshot(
                &controller,
                first_sync_recovery_read,
                &mut refresh_problem,
            )?,
            #[cfg(target_os = "linux")]
            Operation::SelectConnection(_) | Operation::Network(..) => controller.refresh()?,
            Operation::Share(path) => {
                #[cfg(target_os = "linux")]
                let prepared = state
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("Sync state parent unavailable"))?
                    .join("managed/prepared");
                #[cfg(target_os = "macos")]
                let prepared = okilum_sync_controller::sidecar::macos::active_state_directory()?;
                #[cfg(windows)]
                let prepared =
                    okilum_sync_controller::sidecar::windows::bootstrap::active_state_directory()?;
                controller.share_vault(&prepared, &path).with_context(|| {
                    format!(
                        "share vault {} using {}",
                        path.display(),
                        prepared.display()
                    )
                })?
            }
            Operation::Begin(name) => controller.begin_pairing(&name)?,
            Operation::Redeem(url, name) => controller.redeem(&url, &name)?,
            Operation::Approve(id) => controller.approve(id)?,
            Operation::Reject(id) => controller.reject(id)?,
            Operation::Cancel => controller.cancel()?,
            Operation::Catalog(peer) => {
                let catalog = controller.catalog(peer)?;
                let mut snapshot = controller.snapshot()?;
                snapshot.catalog = catalog;
                snapshot
            }
            Operation::Inspect(path) => {
                inspected = Some(direct::inspect_existing(
                    &controller.configuration_paths()?,
                    &path,
                )?);
                controller.snapshot()?
            }
            Operation::Consent(vault) => {
                controller.attach_existing(&vault, true)?;
                controller.snapshot()?
            }
            Operation::Attach(peer, vault, path) | Operation::AttachNew(peer, vault, path) => {
                controller.attach(peer, &vault, &path)?
            }
        };
        guard.check()?;
        {
            first_sync.pending = controller.pending_first_sync()?;
        }
        // Publish folder counts from the same completed action as the snapshot.
        #[cfg(target_os = "linux")]
        let runtime = if refresh_inventory_after_action {
            linux_runtime::inspect(&state, &complete_configs)?
        } else {
            runtime
        };
        #[cfg(all(target_os = "macos", not(test)))]
        if let Err(error) = managed {
            refresh_problem.get_or_insert(error);
        }
        let connection_error = refresh_problem.as_ref().map(user_error);
        #[cfg(target_os = "linux")]
        let connection_error =
            connection_error.or_else(|| linux_runtime::connection_error(&runtime));
        Ok(Output {
            runtime_health,
            first_sync,
            overview: controller.overview().unwrap_or_default(),
            diagnostic: refresh_problem.as_ref().and_then(|error| {
                failure_details("refresh", error)["error"]
                    .as_str()
                    .map(str::to_owned)
            }),
            connection_error,
            controller,
            snapshot,
            inspected,
            selected_destination,
            #[cfg(target_os = "linux")]
            runtimes: runtime.choices,
            #[cfg(target_os = "linux")]
            vaults: reader_history::ReadingHistory::known_vault_roots(
                state
                    .parent()
                    .and_then(Path::parent)
                    .ok_or_else(|| anyhow::anyhow!("Sync profile unavailable"))?,
            )?,
            #[cfg(any(target_os = "macos", windows))]
            vaults: vec![],
        })
    })?
}
#[cfg(target_os = "macos")]
pub fn native_signing_policy(
) -> anyhow::Result<okilum_sync_controller::sidecar::macos::bootstrap::SigningPolicy> {
    use anyhow::Context as _;
    use okilum_sync_controller::sidecar::{
        macos::bootstrap::SigningPolicy, supervisor::ipc::code_requirement::CodeRequirement,
    };
    let team = option_env!("OKILUM_SIGNING_TEAM_ID").context("Sync signing policy unavailable")?;
    let identifier = option_env!("OKILUM_BUNDLE_ID").context("Sync bundle policy unavailable")?;
    Ok(SigningPolicy {
        app: CodeRequirement::team_and_identifier(team, identifier)?,
        helper: CodeRequirement::team_and_identifier(team, &format!("{identifier}.sync"))?,
        runtime: CodeRequirement::team_and_identifier(team, &format!("{identifier}.syncthing"))?,
    })
}
#[cfg(target_os = "macos")]
fn connect_managed_runtime(controller: &Controller) -> anyhow::Result<()> {
    anyhow::ensure!(
        reader_history::isolated_state_directory().is_none()
            || okilum_sync_controller::sidecar::macos::isolation::selected()?.is_some(),
        "Managed account Sync is unavailable from an isolated Reader profile"
    );
    use anyhow::Context as _;
    use okilum_sync_controller::sidecar::macos::bootstrap::{
        connect_current_app, ConnectBudget, ConnectOutcome,
    };
    let policy = native_signing_policy()?;
    // A first Connect prepares Sync and waits for its first helper launch, which
    // on macOS outlasted a single shared budget (#2589).
    match connect_current_app(true, policy, ConnectBudget::CONNECT)
        .context("macOS Sync connection setup failed")?
    {
        ConnectOutcome::Ready {
            config_path,
            device_id,
        } => {
            // Only authenticated REST-ready identity becomes a usable direct target.
            anyhow::ensure!(!device_id.is_empty(), "Sync device identity unavailable");
            controller.set_configurations(vec![config_path])?;
            Ok(())
        }
        ConnectOutcome::RequiresApproval { .. } => {
            anyhow::bail!("macOS Sync approval required; Connect again after approval")
        }
    }
}
#[cfg(windows)]
fn connect_managed_runtime(controller: &Controller) -> anyhow::Result<()> {
    let identity = okilum_sync_controller::sidecar::windows::bootstrap::connect_current_app(true)?;
    controller.set_configurations(vec![identity.config_file])
}
/// The refusals `vault_descriptor::Lifecycle::check_ancestors` reports.
const ARCHIVE_REFUSAL: &str = "This vault is a read-only archive: ";
const UNVERIFIABLE_REFUSAL: &str =
    "Vault writes are blocked because the lifecycle cannot be verified: ";
fn user_error(error: &anyhow::Error) -> String {
    #[cfg(target_os = "macos")]
    {
        use okilum_sync_controller::sidecar::macos::StopExitUnconfirmed;
        if error.is::<StopExitUnconfirmed>() {
            return StopExitUnconfirmed.to_string();
        }
        if error.is::<health::PendingStop>() {
            return health::PendingStop.to_string();
        }
    }
    #[cfg(any(target_os = "macos", all(unix, test)))]
    if let Some(owner) = error.chain().find_map(|cause| {
        cause.downcast_ref::<okilum_sync_controller::sidecar::macos::bundle::UntrustedBundleOwner>()
    }) {
        return owner.user_message();
    }
    #[cfg(target_os = "linux")]
    if error.is::<legacy::PreviousConnection>() {
        return legacy::MESSAGE.into();
    }
    #[cfg(target_os = "linux")]
    if error.is::<linux_runtime::UnreachableManaged>() {
        return linux_runtime::UNREACHABLE_MANAGED.into();
    }
    // #3764: the vault's own lifecycle refuses the change, not the connection.
    // One error in the chain must start with the refusal. These exact checks
    // come before every whole-chain substring check below, so a folder name in
    // the reported path cannot select another message.
    let refused = |prefix: &str| {
        error
            .chain()
            .any(|cause| cause.to_string().starts_with(prefix))
    };
    if refused(UNVERIFIABLE_REFUSAL) {
        return "Sync leaves this vault unchanged because its lifecycle cannot be verified. Check .okilum/vault.json in the vault and its enclosing folders, then refresh.".into();
    }
    if refused(ARCHIVE_REFUSAL) {
        return "This vault is a read-only archive and cannot be modified by Sync.".into();
    }
    let text = format!("{error:#}").to_lowercase();
    if text.contains("sync is disabled") {
        "Sync is disabled. Enable Sync in Settings → Modules, then try Add computer again.".into()
    } else if cfg!(windows)
        && (text.contains("authenticode")
            || text.contains("signed build")
            || text.contains("portable app"))
    {
        "Sync requires the installed signed Windows build with its background helper. Install that build, then try again.".into()
    } else if text.contains("local sync folder") {
        "The local folder could not be created or checked. Choose a location you can write to with an existing parent folder, or use an existing empty folder.".into()
    } else if text.contains("network policy") {
        "The network setting could not be verified. Refresh and try again. Custom connection addresses may need review in Syncthing.".into()
    } else if text.contains("sync setup could not verify") {
        "Sync setup could not verify the bundled connection. Refresh to retry.".into()
    } else if text.starts_with("not connected to ") {
        "The other computer could not be reached. Keep Okilum open there and check that both computers have a network connection.".into()
    } else if text.contains("ignore policy") {
        "This vault’s .stignore needs review before sharing. Required exclusions: .okilum-index, .okilum-save-*, /.claude/worktrees and /worktrees. Includes and negated rules need a separately reviewed policy.".into()
    } else if text.contains("existing synced vault") {
        "This vault already belongs to Syncthing. Use Choose existing synced vault below.".into()
    } else if text.contains("foreign managed sync runtime") {
        "The managed Sync runtime was changed outside Okilum and was left untouched. Restore that runtime, or remove the connection and set Sync up again.".into()
    } else if text.contains("existing managed sync runtime refused") {
        "The managed Sync runtime could not be updated safely and was left untouched.".into()
    } else if cfg!(target_os = "linux") && text.contains("packaged") {
        "This build does not include the verified Sync runtime. Install a Linux beta with Sync and try again.".into()
    } else if text.contains("select the managed sync connection")
        || cfg!(target_os = "linux") && text.contains("managed")
    {
        "Sharing an ordinary vault requires the bundled Sync connection. Keep existing Syncthing vaults on Choose existing synced vault.".into()
    } else if text.contains("choose a sync connection") {
        "Choose which existing Sync connection to use below, then try again.".into()
    } else if text.contains("approval") {
        "Allow Okilum Sync in macOS System Settings → General → Login Items, then choose Connect again.".into()
    } else if text.contains("signing") || text.contains("bundle") || text.contains("runtime") {
        "A verified Sync runtime is not available in this build. Install a signed beta that includes Sync and try again.".into()
    } else if text.contains("nonempty") || text.contains("non-empty") {
        "This folder already contains files. Your files have not changed. Return to Choose folder to review a lossless merge preview.".into()
    } else if text.contains("expired") {
        "This pairing URL expired. Create a new one on the other computer.".into()
    } else if text.contains("unsupported syncthing version")
        || text.contains("unsupported inventory version")
    {
        "This Syncthing version is not supported. Check again after using Syncthing v2.1.6 or v2.1.7."
            .into()
    } else if text.contains("owned replica") || text.contains("destination directory identity") {
        // #3764: a received vault's own Syncthing folder no longer matches what
        // Okilum set up. Nothing is wrong with the connection; the folder was left alone.
        "A received vault's Sync settings changed outside Okilum, so Okilum left that vault untouched. Open Details to see what changed.".into()
    } else if text.contains("daemon")
        || text.contains("configuration")
        || text.contains("syncthing")
    {
        "No compatible Syncthing connection is available. Select the existing instance explicitly, or check its connection and refresh.".into()
    } else if text.contains("attached replica identity changed") {
        #[cfg(target_os = "macos")]
        {
            "The saved vault identity needs repair. Use Fix to reconnect this computer's existing Sync."
                .into()
        }
        #[cfg(not(target_os = "macos"))]
        {
            "The saved vault identity does not match this connection. Choose the existing Sync connection if it is the same computer."
                .into()
        }
    } else if text.contains("reject") {
        "The other computer declined pairing. Create a new pairing URL to try again.".into()
    } else {
        "Sync could not finish this step. Check the connection on both computers, then try again."
            .into()
    }
}

/// #3764: a Sync read that completed with a failed refresh still shows its
/// banner, so its redacted cause must reach `reader-diagnostic.log` too. The
/// same unchanged cause is logged once, not on every background re-check.
fn refresh_failure_event(
    action: &str,
    shown: Option<&str>,
    diagnostic: Option<&str>,
) -> Option<serde_json::Value> {
    let diagnostic = diagnostic.filter(|d| shown != Some(*d))?;
    Some(serde_json::json!({
        "action": action,
        "stage": "refresh",
        "error": diagnostic,
    }))
}
/// #3764: Share on a vault Syncthing already syncs opens the existing-vault
/// review, as Linux `route_share` does, before managed-runtime preparation or
/// `share_vault` can refuse it with an error.
#[cfg(any(target_os = "macos", windows, test))]
fn route_existing_share(
    controller: &Controller,
    operation: Operation,
) -> anyhow::Result<Operation> {
    match operation {
        Operation::Share(path) if controller.is_existing_synced_vault(&path)? => {
            Ok(Operation::Inspect(path))
        }
        other => Ok(other),
    }
}
#[cfg(any(target_os = "macos", windows, test))]
fn prepare_native_runtime(
    controller: &Controller,
    operation: &Operation,
    connect: impl FnOnce(&Controller) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    // Creating an invitation uses the app's pairing listener and identity only.
    // Opening Settings and Add computer must not depend on SMAppService approval,
    // global process inventory, signing checks or the bounded runtime startup.
    if matches!(operation, Operation::Share(_)) {
        #[cfg(windows)]
        {
            let configs = controller.configuration_paths()?;
            let managed = okilum_sync_controller::sidecar::discovery::managed_configuration_path(
                &okilum_sync_controller::sidecar::windows::bootstrap::active_state_directory()?,
            )?;
            let selected = configs
                .first()
                .map(|path| path.canonicalize())
                .transpose()?;
            let managed = managed.map(|path| path.canonicalize()).transpose()?;
            anyhow::ensure!(
                configs.is_empty() || (configs.len() == 1 && managed == selected),
                "Use Choose existing synced vault for an external Windows Sync connection"
            );
        }
        #[cfg(target_os = "macos")]
        {
            let configs = controller.configuration_paths()?;
            if !configs.is_empty() {
                let managed =
                    okilum_sync_controller::sidecar::discovery::managed_configuration_path(
                        &okilum_sync_controller::sidecar::macos::active_state_directory()?,
                    )?;
                anyhow::ensure!(
                    configs.len() == 1 && managed.as_ref().is_some_and(|p| p == &configs[0]),
                    "Use Choose existing synced vault for an external Mac Sync connection"
                );
            }
        }
        return connect(controller);
    }
    if matches!(
        operation,
        Operation::Redeem(..)
            | Operation::Attach(..)
            | Operation::AttachNew(..)
            | Operation::ReviewDestination(..)
    ) && controller.configuration_paths()?.is_empty()
    {
        connect(controller)?;
    }
    Ok(())
}

#[path = "reader_settings_sync/failure.rs"]
mod failure;
use failure::failure_details;

#[path = "reader_settings_sync/presentation.rs"]
pub mod presentation;

#[cfg(unix)]
#[path = "reader_settings_sync/cli.rs"]
pub mod cli;
#[cfg(unix)]
#[path = "reader_settings_sync/control.rs"]
mod control;
#[path = "reader_settings_sync/epoch.rs"]
mod epoch;
mod first_sync;
#[cfg(all(test, unix))]
#[path = "reader_settings_sync/tests.rs"]
mod tests;
#[path = "reader_settings_sync/view.rs"]
mod view;

#[cfg(target_os = "linux")]
#[path = "reader_settings_sync/linux_runtime.rs"]
mod linux_runtime;

#[cfg(target_os = "linux")]
#[path = "reader_settings_sync/legacy.rs"]
mod legacy;

#[path = "reader_settings_sync/destination.rs"]
mod destination;

#[path = "reader_settings_sync/advanced.rs"]
mod advanced;

#[path = "reader_settings_sync/ignore_editor.rs"]
mod ignore_editor;

#[path = "reader_settings_sync/health.rs"]
mod health;
#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
pub use health::{capture_helper_before_update, relocate_moved_app, restart_replaced_helper};

#[cfg(all(target_os = "macos", not(test), feature = "test-support"))]
pub use isolated_helper_lifecycle::{
    capture_helper_before_update, relocate_moved_app, restart_replaced_helper,
};

// Cargo can unify dev-dependency features into the regular app binary when
// building all targets. That binary still imports these entry points, but an
// isolated test-support build must never touch the account's Sync helper.
#[cfg(all(target_os = "macos", not(test), feature = "test-support"))]
mod isolated_helper_lifecycle {
    use okilum_sync_controller::sidecar::macos::{relocation, replaced};

    pub fn capture_helper_before_update() -> anyhow::Result<bool> {
        Ok(false)
    }

    pub fn relocate_moved_app() -> anyhow::Result<Option<relocation::Outcome>> {
        Ok(None)
    }

    pub fn restart_replaced_helper(
        _: &okilum_t3::NetworkAccess,
    ) -> anyhow::Result<Option<replaced::Outcome>> {
        Ok(None)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    pub use super::draw_sync_fixture;
    pub use super::presentation::Step;
    use super::*;
    use okilum_sync_controller::direct::{self, Controller, Snapshot};
    use std::sync::{Arc, Mutex};

    pub fn has_background_sync(cx: &App) -> bool {
        cx.has_global::<BackgroundSync>()
    }

    pub fn background_sync(cx: &App) -> Entity<SyncSettings> {
        cx.global::<BackgroundSync>().0.clone()
    }

    pub fn fixture(window: &mut Window, cx: &mut Context<SyncSettings>) -> SyncSettings {
        SyncSettings {
            health: Default::default(),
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
            name: Some(
                cx.new(|cx| InputState::new(window, cx).placeholder("This computer’s name")),
            ),
            invitation: Some(
                cx.new(|cx| InputState::new(window, cx).placeholder("Paste pairing URL")),
            ),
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

    pub fn snapshot(pending: Option<direct::Pending>) -> Snapshot {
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
            status: "Not connected yet".into(),
        }
    }

    pub fn install_error_worker(
        cx: &mut App,
        f: impl Fn() -> anyhow::Error + Send + Sync + 'static,
    ) {
        cx.set_global(TestWorker(Arc::new(move |_| Err(f()))));
    }

    pub fn guided_worker(
        cx: &mut gpui::TestAppContext,
        states: Vec<Snapshot>,
    ) -> Arc<Mutex<Vec<&'static str>>> {
        let directory = tempfile::tempdir().unwrap();
        let controller = Controller::open(directory.path().join("direct"), vec![]).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let states = Arc::new(Mutex::new(std::collections::VecDeque::from(states)));
        let recorded = calls.clone();
        cx.update(|cx| {
            cx.set_global(TestWorker(Arc::new(move |operation| {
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

    pub fn assert_visible(visual: &mut gpui::VisualTestContext, selector: &'static str) {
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

    impl SyncSettings {
        pub fn test_set_wizard(&mut self, step: Option<Step>) {
            self.presentation.wizard = step;
        }
        pub fn test_invitation(&self) -> Option<Entity<InputState>> {
            self.invitation.clone()
        }
        pub fn test_name(&self) -> Option<Entity<InputState>> {
            self.name.clone()
        }
        pub fn test_set_receiving(&mut self, receiving: bool) {
            self.receiving = receiving;
        }
        pub fn test_receiving(&self) -> bool {
            self.receiving
        }
        #[cfg(target_os = "linux")]
        pub fn test_first_runtime_selected(&self) -> bool {
            self.runtimes[0].selected
        }
        pub fn test_set_scroll_offset(&mut self, offset: Point<Pixels>) {
            self.scroll.set_offset(offset);
        }
        pub fn test_set_error(&mut self, error: Option<String>) {
            self.error = error;
        }
        pub fn test_error(&self) -> Option<&str> {
            self.error.as_deref()
        }
        pub fn test_snapshot(&self) -> Option<&Snapshot> {
            self.snapshot.as_ref()
        }
        pub fn test_busy(&self) -> bool {
            self.busy
        }
        pub fn test_run_begin(&mut self, name: String, cx: &mut Context<Self>) {
            self.run(Operation::Begin(name), cx);
        }
        pub fn test_run_attach(
            &mut self,
            peer: uuid::Uuid,
            vault_id: String,
            path: PathBuf,
            cx: &mut Context<Self>,
        ) {
            self.run(Operation::Attach(peer, vault_id, path), cx);
        }
    }
}
