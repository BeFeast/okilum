//! #1521: Projects and T3 are optional. A plain local Reader never contacts
//! them on its own; only an explicit Projects view does.
//!
//! Two instruments, each with a positive control:
//! - `t3_probe` sees every entry into the T3 connection points
//!   (`t3_gateways`, `manager_gateway`) and can block or gate them;
//! - on Linux, the `libc_boundary` shim, preloaded into a dedicated child
//!   process only, sees every socket connect, name lookup and process
//!   spawn of the same flows with the real T3 transports, so no path
//!   elsewhere in the shell (MCP client, T3 session HTTP, T3 streams,
//!   native clients, Kibana, link fetches, helper processes) can
//!   reach out unnoticed.
//!
//! Moved from `okilum-shell/src/reader_project_navigation.rs` with unchanged
//! names and assertions (#4008, epic #3241).
use gpui::{TestAppContext, VisualTestContext};
use okilum_shell::reader_project_navigation_fixture::{
    self as harness, Launch, Section, WorkspaceReader, WorkspaceRef,
};
use okilum_shell_kit::quick_open::{PaletteItem, PaletteSection};
use okilum_shell_project::reader_project_navigation::t3_probe::{self, Probe};
use okilum_t3::projects::icon::ProjectIcon;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

macro_rules! diagnostic_error {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

type GatewayResult<T> = std::result::Result<T, okilum_t3::GatewayError>;

const UNREACHABLE: &str = "test T3 endpoint is unreachable";
/// How long the blocking fake T3 holds the thread that calls it.
const HUNG_T3: Duration = Duration::from_secs(30);
/// The least slack over the same-host baseline a blocked run gets; only
/// a wait on `HUNG_T3` could use it up.
const MARGIN: Duration = Duration::from_secs(5);
/// How long the libc boundary child may run before it is killed.
#[cfg(target_os = "linux")]
const CHILD_DEADLINE: Duration = Duration::from_secs(60);
/// How long a listener may take to report a connection made to it.
const READY: Duration = Duration::from_secs(2);

/// T3 that never answers: every attempted operation is recorded, then
/// blocks for `delay`, if set, and fails as an unreachable server does.
#[derive(Default)]
struct UnreachableT3 {
    calls: Mutex<Vec<&'static str>>,
    delay: Mutex<Option<Duration>>,
    /// When set, pending questions answer with these ids (#2346).
    pending: Mutex<Option<Vec<String>>>,
}
impl UnreachableT3 {
    fn attempt(&self, operation: &'static str) {
        self.calls.lock().unwrap().push(operation);
        let delay = *self.delay.lock().unwrap();
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
    }
    fn fail<T>(&self, operation: &'static str) -> GatewayResult<T> {
        self.attempt(operation);
        Err(okilum_t3::GatewayError::Unreachable(UNREACHABLE.into()))
    }
    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }
}
impl okilum_t3::ManagerGateway for UnreachableT3 {
    fn start_manager(&self, _: &str, _: &str, _: &str) -> GatewayResult<String> {
        self.fail("start_manager")
    }
    fn status(&self) -> okilum_t3::GatewayStatus {
        self.attempt("status");
        okilum_t3::GatewayStatus::NotConnected
    }
    fn token_expires_at(&self) -> Option<u64> {
        self.attempt("token_expires_at");
        None
    }
    fn server_identity(&self) -> GatewayResult<okilum_t3::ServerIdentity> {
        self.fail("server_identity")
    }
    fn list_projects(&self) -> GatewayResult<Vec<okilum_t3::Project>> {
        self.fail("list_projects")
    }
    fn read_project(&self, _: &str) -> GatewayResult<okilum_t3::Project> {
        self.fail("read_project")
    }
    fn set_project_icon(
        &self,
        _: &str,
        _: Option<&ProjectIcon>,
    ) -> GatewayResult<okilum_t3::Project> {
        self.fail("set_project_icon")
    }
    fn create_project(&self, _: &str, _: &str) -> GatewayResult<okilum_t3::Project> {
        self.fail("create_project")
    }
    fn list_threads(&self, _: &str) -> GatewayResult<Vec<okilum_t3::ThreadSummary>> {
        self.fail("list_threads")
    }
    fn read_thread(&self, _: &okilum_t3::ThreadQuery) -> GatewayResult<okilum_t3::ThreadPage> {
        self.fail("read_thread")
    }
    fn send_message(
        &self,
        _: &okilum_t3::OutgoingMessage,
    ) -> GatewayResult<okilum_t3::SendReceipt> {
        self.fail("send_message")
    }
    fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
        let pending = self.pending.lock().unwrap().clone();
        match pending {
            Some(ids) => {
                self.attempt("pending_requests");
                Ok(ids)
            }
            None => self.fail("pending_requests"),
        }
    }
    fn capabilities(&self) -> GatewayResult<okilum_t3::Capabilities> {
        self.fail("capabilities")
    }
    fn thread_configuration(&self, _: &str) -> GatewayResult<okilum_t3::ThreadConfiguration> {
        self.fail("thread_configuration")
    }
    fn configure_model(
        &self,
        _: &str,
        _: &okilum_t3::ModelSelection,
    ) -> GatewayResult<okilum_t3::ThreadConfiguration> {
        self.fail("configure_model")
    }
}

/// The configured T3 origin: a loopback listener that only counts the
/// connections something opened to it.
struct Endpoint {
    listener: std::net::TcpListener,
    accepted: usize,
}
impl Endpoint {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            listener,
            accepted: 0,
        }
    }
    fn origin(&self) -> String {
        format!("http://{}", self.listener.local_addr().unwrap())
    }
    /// Connections accepted so far, waiting up to `READY` for `expected`.
    fn accepted_within(&mut self, expected: usize) -> usize {
        let deadline = Instant::now() + READY;
        loop {
            while let Ok((stream, _)) = self.listener.accept() {
                drop(stream);
                self.accepted += 1;
            }
            if self.accepted >= expected || Instant::now() >= deadline {
                return self.accepted;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn probe(t3: &Arc<UnreachableT3>) -> Arc<Probe> {
    let gateway: Arc<dyn okilum_t3::ManagerGateway> = t3.clone();
    Arc::new(Probe {
        gateway: Some(gateway),
        ..Default::default()
    })
}

/// Nothing reached T3: no sweep, connection, transport or operation.
fn assert_no_t3(probe: &Probe, t3: &UnreachableT3, reader: &WorkspaceRef<'_>, after: &str) {
    assert_eq!(probe.sweeps.load(SeqCst), 0, "{after}: no T3 sweep");
    assert!(
        probe.connects.lock().unwrap().is_empty(),
        "{after}: no T3 connection"
    );
    assert_eq!(
        probe.manager_gateways.load(SeqCst),
        0,
        "{after}: no Manager transport"
    );
    assert_eq!(t3.calls(), [] as [&str; 0], "{after}: no T3 operation");
    assert_quiet_reader(reader, after);
}

/// No T3 state, status or panel anywhere in the Reader.
fn assert_quiet_reader(reader: &WorkspaceRef<'_>, after: &str) {
    assert!(reader.t3_gateways_empty(), "{after}");
    assert!(reader.t3_statuses_empty(), "{after}: no T3 status");
    assert!(!reader.dashboard_visible(), "{after}");
    assert!(reader.active_project_folder().is_none(), "{after}");
}

fn assert_no_error_toast(visual: &mut VisualTestContext, after: &str) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("reader-error-toast").is_none(),
        "{after}: no T3 prompt or error"
    );
}

/// The Projects page picker shows the connection error and no projects.
fn assert_picker_unreachable(
    reader: &WorkspaceReader,
    visual: &VisualTestContext,
    detail: Option<&str>,
) {
    let picker = reader.read_with(visual, |r| r.projects_picker().unwrap());
    picker.read_with(visual, |picker, _| {
        match detail {
            Some(detail) => assert!(picker
                .model()
                .connection_error()
                .is_some_and(|error| error.contains(detail))),
            None => assert!(picker.model().connection_error().is_some()),
        }
        assert!(picker.model().groups().is_empty());
    });
}

fn local_vault(root: &Path) {
    std::fs::create_dir_all(root.join("Notes")).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\nA plain local note.\n").unwrap();
    std::fs::write(
        root.join("Notes/Second.md"),
        "# Second\n\nmeridian lives here\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app.log"),
        "2026-10-30T10:00:00Z INFO reader started\n2026-10-30T10:00:01Z WARN local only\n",
    )
    .unwrap();
}

/// A project with a manager thread, its T3 at `origin`, saved as a
/// connection too.
fn configured_project(root: &Path, state: &Path, origin: &str) {
    let folder = root.join("Dev/Areas/okilum");
    std::fs::create_dir_all(folder.join("ops")).unwrap();
    std::fs::write(
        folder.join("ops/project.yaml"),
        format!(
            "name: Okilum\nkind: knowledge\nt3:\n  schema_version: 1\n  environment: test\n  origin: {origin}\n  manager: {{project_id: okilum, thread_id: 'mcp:manager', workspace_mode: local}}\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(state).unwrap();
    std::fs::write(
        state.join("t3-connections.json"),
        serde_json::to_vec(&std::collections::BTreeMap::from([("test", origin)])).unwrap(),
    )
    .unwrap();
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
}

fn open_reader<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    state: &Path,
) -> (WorkspaceReader, &'a mut VisualTestContext) {
    WorkspaceReader::open(
        cx,
        Launch {
            vault: Some(root.to_owned()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(state.with_extension("index")),
            session_directory: Some(state.to_owned()),
            ..Default::default()
        },
    )
}

fn search(reader: &WorkspaceReader, visual: &mut VisualTestContext, text: &str) -> Vec<String> {
    reader.update(visual, |r| {
        assert!(r.has_searcher(), "the index publishes before searching");
        r.open_quick_open(true);
        r.set_quick_open_query(text);
        r.refresh_quick_open();
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        let rows = r.quick_open_rows();
        r.close_quick_open();
        rows
    })
}

/// The ordinary local paths after startup, each through the Reader's own
/// entry point: a note, search, Recent and Pinned in the command
/// palette, and a log from the Logs section.
fn use_local_reader(reader: &WorkspaceReader, visual: &mut VisualTestContext) {
    reader.update(visual, |r| r.open_note("Notes/Second.md"));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_eq!(r.current_rel(), "Notes/Second.md"));

    assert_eq!(search(reader, visual, "meridian"), ["Notes/Second.md"]);

    reader.update(visual, |r| {
        r.open_note("start.md");
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        r.toggle_pin("Notes/Second.md");
        r.open_quick_open(false);
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert!(
            r.recent_paths().iter().any(|p| p == "Notes/Second.md"),
            "the opened note is a recent"
        );
        let notes: Vec<_> = r
            .palette_items()
            .into_iter()
            .enumerate()
            .filter_map(|(ix, (section, item))| match item {
                PaletteItem::Note(entry) => Some((ix, section, entry.path)),
                _ => None,
            })
            .collect();
        let pinned = notes
            .iter()
            .find(|(_, section, path)| {
                *section == PaletteSection::Pinned && path == "Notes/Second.md"
            })
            .unwrap_or_else(|| panic!("the pin is in the palette: {notes:?}"));
        r.open_palette_item(pinned.0);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(!r.quick_open_is_open());
        assert_eq!(r.current_rel(), "Notes/Second.md", "the pin opened");
    });

    reader.update(visual, |r| r.show_app_section(Section::Logs));
    visual.run_until_parked();
    // As the Logs section's row does.
    reader.update(visual, |r| {
        r.set_section(Section::Reader);
        r.preview_file("app.log");
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        let (rel, log) = r.file_preview().expect("the log is open");
        assert_eq!(rel, "app.log");
        assert!(log, "the log viewer reads it");
    });
}

/// Startup and the local paths of a fresh profile in `directory`: no
/// project.yaml, no saved T3 connection. The T3 counters are checked
/// after each stage; the elapsed time is returned for the backstop.
fn fresh_local_run<'a>(
    cx: &'a mut TestAppContext,
    directory: &Path,
    probe: &Probe,
    t3: &UnreachableT3,
) -> (WorkspaceReader, &'a mut VisualTestContext, Duration) {
    let root = directory.join("vault");
    local_vault(&root);
    let state = directory.join("state");
    let started = Instant::now();
    let (reader, visual) = open_reader(cx, &root, &state);
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_no_t3(probe, t3, r, "startup"));
    assert_no_error_toast(visual, "startup");
    use_local_reader(&reader, visual);
    let elapsed = started.elapsed();
    reader.read_with(visual, |r| {
        assert_no_t3(probe, t3, r, "local paths");
        assert!(r.t3_entries_empty(), "no connection means no projects");
        assert_eq!(r.discovered_projects(), 0);
        assert!(r.projects_picker().is_none() && !r.project_switcher_open());
    });
    assert_no_error_toast(visual, "local paths");
    assert!(!state.join("t3-connections.json").exists());
    (reader, visual, elapsed)
}

/// A fresh profile never contacts T3, so it never waits on it either:
/// the counters are the assertion. The backstop times the same flows on
/// this host twice, first with a T3 that answers at once, then with one
/// that blocks every sweep and call for `HUNG_T3`; the blocked run must
/// stay within the baseline plus a generous margin and below `HUNG_T3`.
#[gpui::test]
fn a_fresh_local_profile_never_contacts_or_waits_on_t3(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let t3 = Arc::new(UnreachableT3::default());
    let probe = probe(&t3);
    let _installed = t3_probe::install(probe.clone());
    init(cx);

    let (_, _, baseline) = fresh_local_run(cx, &temp.path().join("baseline"), &probe, &t3);
    *probe.delay.lock().unwrap() = Some(HUNG_T3);
    *t3.delay.lock().unwrap() = Some(HUNG_T3);
    let (reader, visual, blocked) = fresh_local_run(cx, &temp.path().join("blocked"), &probe, &t3);
    let bound = baseline + baseline.max(MARGIN);
    diagnostic_error!(
        "#1521 same-host timing: baseline {baseline:?}, blocking T3 {blocked:?}, bound {bound:?}"
    );
    assert!(
        blocked < bound && blocked < HUNG_T3,
        "with T3 blocked the local paths took {blocked:?} (baseline {baseline:?}, bound {bound:?}): they waited on T3"
    );

    reader.update(visual, |r| r.show_app_section(Section::Projects));
    visual.run_until_parked();
    assert_eq!(probe.sweeps.load(SeqCst), 0, "no configured T3 connection");
    assert_eq!(t3.calls(), [] as [&str; 0]);
    assert_picker_unreachable(&reader, visual, None);
    assert!(!temp
        .path()
        .join("blocked/state/t3-connections.json")
        .exists());
}

/// Projects configured, T3 unreachable: the Reader stays local and
/// usable, also while the Projects view waits on a blocked T3, and the
/// unreachable status shows in the Projects view only, once opened.
#[gpui::test]
fn configured_projects_stay_lazy_and_an_unreachable_t3_shows_only_in_projects(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    local_vault(&root);
    let mut endpoint = Endpoint::new();
    let origin = endpoint.origin();
    let state = temp.path().join("state");
    configured_project(&root, &state, &origin);
    let t3 = Arc::new(UnreachableT3::default());
    let probe = probe(&t3);
    let (release, gate) = async_channel::bounded(1);
    *probe.gate.lock().unwrap() = Some(gate);
    let _installed = t3_probe::install(probe.clone());
    init(cx);

    let (reader, visual) = open_reader(cx, &root, &state);
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_no_t3(&probe, &t3, r, "startup"));
    assert_no_error_toast(visual, "startup");

    use_local_reader(&reader, visual);
    reader.read_with(visual, |r| {
        assert_eq!(
            probe.sweeps.load(SeqCst),
            1,
            "the names palette requests Projects"
        );
        assert!(
            r.palette_projects("", 8).is_empty(),
            "a manifest is not a T3 listing"
        );
        assert!(r.projects_picker().is_none());
    });
    assert_no_error_toast(visual, "local paths");

    reader.update(visual, |r| r.show_app_section(Section::Projects));
    visual.run_until_parked();
    assert_eq!(
        probe.sweeps.load(SeqCst),
        1,
        "the page shares the palette request"
    );
    assert!(
        probe.connects.lock().unwrap().is_empty(),
        "T3 is still blocked"
    );

    // The blocked sweep does not hold up the local Reader.
    reader.update(visual, |r| r.open_note("start.md"));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_eq!(r.current_rel(), "start.md"));
    assert_eq!(search(&reader, visual, "meridian"), ["Notes/Second.md"]);
    reader.read_with(visual, |r| {
        assert!(r.t3_statuses_empty(), "T3 is still blocked");
    });
    assert_eq!(t3.calls(), [] as [&str; 0]);
    assert_no_error_toast(visual, "a blocked T3");

    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(
        *probe.connects.lock().unwrap(),
        [("test".to_owned(), origin.clone())]
    );
    // The picker reads the selected server identity when starting the directory.
    assert_eq!(t3.calls(), ["list_projects", "server_identity"]);
    assert_eq!(probe.manager_gateways.load(SeqCst), 0);
    assert_picker_unreachable(&reader, visual, Some(UNREACHABLE));
    reader.read_with(visual, |r| assert!(r.active_project_folder().is_none()));
    assert_no_error_toast(visual, "an unreachable T3");

    // No real transport bypassed the fake. Positive control: a
    // connection to the endpoint is counted once the listener has it.
    assert_eq!(
        endpoint.accepted_within(0),
        0,
        "nothing reached the T3 origin"
    );
    let _client = std::net::TcpStream::connect(endpoint.listener.local_addr().unwrap()).unwrap();
    assert_eq!(endpoint.accepted_within(1), 1);
}

#[gpui::test]
fn disabled_agents_block_explicit_entries_and_revoke_a_running_module_without_restart(
    cx: &mut TestAppContext,
) {
    use okilum_shell_kit::reader_features::Feature;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    local_vault(&root);
    let endpoint = Endpoint::new();
    configured_project(&root, &state, &endpoint.origin());
    let original = std::fs::read(root.join("start.md")).unwrap();
    let t3 = Arc::new(UnreachableT3::default());
    let probe = probe(&t3);
    let _installed = t3_probe::install(probe.clone());
    init(cx);
    cx.update(|cx| okilum_shell_kit::reader_features::install(&state, cx));
    let (reader, visual) = open_reader(cx, &root, &state);
    visual.run_until_parked();
    assert!(visual.debug_bounds("title-switcher").is_none());
    reader.update(visual, |reader| reader.show_app_section(Section::Projects));
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        assert_no_t3(&probe, &t3, reader, "disabled explicit Projects")
    });
    assert_eq!(search(&reader, visual, "meridian"), ["Notes/Second.md"]);
    visual.update(|_, cx| harness::set_feature_enabled(Feature::Agents, true, cx));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("title-switcher").is_some(),
        "enabled UI appears without restart"
    );
    reader.update(visual, |reader| reader.show_app_section(Section::Projects));
    visual.run_until_parked();
    assert!(
        probe.sweeps.load(SeqCst) > 0,
        "positive control: the enabled entry reaches the real connection path"
    );
    assert!(
        !t3.calls().is_empty(),
        "positive control: T3 operations ran"
    );
    visual.update(|_, cx| harness::set_feature_enabled(Feature::Agents, false, cx));
    visual.run_until_parked();
    let before = t3.calls();
    reader.update(visual, |reader| reader.show_app_section(Section::Projects));
    visual.executor().advance_clock(Duration::from_secs(16));
    visual.run_until_parked();
    assert_eq!(
        t3.calls(),
        before,
        "disabled module cannot restart from a stale action/timer"
    );
    reader.read_with(visual, |reader| {
        assert!(reader.active_project_folder().is_none());
        assert!(!reader.project_open());
    });
    assert_eq!(std::fs::read(root.join("start.md")).unwrap(), original);
}

#[cfg(target_os = "linux")]
const BOUNDARY_CHILD: &str = "OKILUM_1521_LIBC_BOUNDARY_CHILD";

/// The same flows with the real T3 transports and no fake, watched at
/// the libc boundary (see `libc_boundary`) in a child process of their
/// own, run with a deadline and killed and reaped past it: a fresh profile, then a configured project whose T3 refuses
/// every connection. Neither opens a socket, looks up a name or spawns
/// a process; the Projects view then really connects to the configured
/// origin, and only there shows T3 as unreachable.
#[cfg(target_os = "linux")]
#[gpui::test]
fn local_reader_flows_open_no_socket_lookup_or_process(cx: &mut TestAppContext) {
    const NAME: &str = "reader_project_navigation::local_reader_without_t3_tests::local_reader_flows_open_no_socket_lookup_or_process";
    if std::env::var_os(BOUNDARY_CHILD).is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(BOUNDARY_CHILD, "1");
        // Loopback only: no proxy may stand between reqwest and the origin.
        for proxy in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            child.env_remove(proxy);
        }
        let scratch = tempfile::tempdir().unwrap();
        let shim = super::libc_boundary::build(scratch.path());
        let (stdout, stderr) = (scratch.path().join("stdout"), scratch.path().join("stderr"));
        child
            .env("LD_PRELOAD", &shim)
            .env(super::libc_boundary::EVENTS, scratch.path().join("events"))
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap());
        let mut running = child.spawn().expect("run the libc boundary child");
        let deadline = Instant::now() + CHILD_DEADLINE;
        let status = loop {
            if let Some(status) = running.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = running.kill();
                running.wait().expect("reap the killed child");
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let stdout = std::fs::read_to_string(&stdout).unwrap_or_default();
        let stderr = std::fs::read_to_string(&stderr).unwrap_or_default();
        let Some(status) = status else {
            panic!("libc boundary child killed after {CHILD_DEADLINE:?}\n{stdout}\n{stderr}");
        };
        assert!(
            status.success() && stdout.contains("test result: ok. 1 passed"),
            "libc boundary child failed: {status}\n{stdout}\n{stderr}"
        );
        return;
    }

    super::libc_boundary::arm();
    // Real transports, with the token a connected keychain would hold.
    let probe = Arc::new(Probe {
        token: Some(okilum_t3::StoredToken {
            access_token: "synthetic-1521".into(),
            expires_at: u64::MAX,
            scope: "mcp".into(),
            client_id: "okilum-test".into(),
        }),
        ..Default::default()
    });
    let _installed = t3_probe::install(probe.clone());
    init(cx);
    let temp = tempfile::tempdir().unwrap();

    let fresh = temp.path().join("fresh");
    local_vault(&fresh);
    let fresh_state = temp.path().join("fresh-state");
    {
        let (reader, visual) = open_reader(cx, &fresh, &fresh_state);
        visual.run_until_parked();
        use_local_reader(&reader, visual);
        reader.read_with(visual, |r| assert_quiet_reader(r, "fresh profile"));
        assert_no_error_toast(visual, "fresh profile");
    }
    assert_eq!(
        super::libc_boundary::events(),
        [] as [String; 0],
        "a fresh profile reaches out to nothing"
    );

    // T3 accepts and drops every connection, so each attempt fails fast.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = {
        let (accepted, stop) = (accepted.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        drop(stream);
                        accepted.fetch_add(1, SeqCst);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        })
    };
    let configured = temp.path().join("configured");
    local_vault(&configured);
    let configured_state = temp.path().join("configured-state");
    configured_project(&configured, &configured_state, &format!("http://{address}"));
    let (reader, visual) = open_reader(cx, &configured, &configured_state);
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_quiet_reader(r, "configured project at startup");
        assert!(r.palette_projects("", 8).is_empty());
    });
    assert_no_error_toast(visual, "configured project");
    assert_eq!(
        super::libc_boundary::events(),
        [] as [String; 0],
        "a configured project is not contacted until asked"
    );
    assert_eq!(accepted.load(SeqCst), 0);
    assert_eq!(probe.sweeps.load(SeqCst), 0);

    // Positive control, same instrument: the Projects view connects to
    // the configured T3 through the real MCP and session transports.
    reader.update(visual, |r| r.show_app_section(Section::Projects));
    visual.run_until_parked();
    assert!(probe.sweeps.load(SeqCst) > 0, "the Projects view asks T3");
    assert_eq!(
        *probe.connects.lock().unwrap(),
        [("test".to_owned(), format!("http://{address}"))]
    );
    let events = super::libc_boundary::events();
    assert!(
        events.contains(&format!("connect {address}")),
        "the Projects view connects to T3: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| event == &format!("connect {address}")),
        "nothing but the configured T3: {events:?}"
    );
    let deadline = Instant::now() + READY;
    while accepted.load(SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        accepted.load(SeqCst) > 0,
        "the T3 origin saw the connection"
    );
    stop.store(true, SeqCst);
    server.join().unwrap();
    let picker = reader.read_with(visual, |r| r.projects_picker().unwrap());
    picker.read_with(visual, |picker, _| {
        assert!(picker.model().connection_error().is_some());
    });
    reader.read_with(visual, |r| assert!(r.active_project_folder().is_none()));
    assert_no_error_toast(visual, "an unreachable T3");

    // Positive controls for the T3 stream transport, lookup and spawn.
    let before = super::libc_boundary::events().len();
    let _ = tungstenite::connect(format!("ws://{address}/"));
    assert!(super::libc_boundary::events()[before..].contains(&format!("connect {address}")));
    let before = super::libc_boundary::events().len();
    let _ = std::net::ToSocketAddrs::to_socket_addrs(&("localhost", 80));
    assert!(super::libc_boundary::events()[before..]
        .iter()
        .any(|event| event == "getaddrinfo localhost"));
    assert_eq!(super::libc_boundary::spawns(), 0);
    let _ = std::process::Command::new("true").status();
    assert!(super::libc_boundary::spawns() > 0, "a spawn is seen");
}

/// #2346: Waiting for me asks T3 for the bound manager's pending questions
/// only while Now is shown, with the exact source identity. Disabling Now
/// sends nothing, also for a read already waiting to connect.
#[gpui::test]
fn now_waiting_reads_pending_questions_only_while_now_is_shown(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    local_vault(&root);
    let endpoint = Endpoint::new();
    let state = temp.path().join("state");
    configured_project(&root, &state, &endpoint.origin());
    let t3 = Arc::new(UnreachableT3::default());
    *t3.pending.lock().unwrap() = Some(vec!["q1".into()]);
    let probe = probe(&t3);
    let _installed = t3_probe::install(probe.clone());
    init(cx);
    let (reader, visual) = open_reader(cx, &root, &state);
    visual.run_until_parked();
    let files = |root: &Path| {
        let mut files = Vec::new();
        let mut pending = vec![root.to_owned()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                if metadata.is_dir() {
                    pending.push(entry.path());
                } else {
                    files.push((entry.path(), metadata.len(), metadata.modified().ok()));
                }
            }
        }
        files.sort();
        files
    };
    let before = files(&root);
    let asked = |t3: &UnreachableT3| {
        t3.calls()
            .iter()
            .filter(|call| **call == "pending_requests")
            .count()
    };

    reader.update(visual, |r| r.refresh_service_metadata());
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.discovered());
        assert_eq!(r.discovered_projects(), 1);
        assert_eq!(r.waiting_view().sources, 0);
    });
    assert_eq!(asked(&t3), 0, "Tree never reads Waiting");

    reader.update(visual, |r| r.set_now_enabled(true));
    visual.run_until_parked();
    assert_eq!(asked(&t3), 1, "showing Now reads once; no poller");
    reader.read_with(visual, |r| {
        let view = r.waiting_view();
        assert!(!view.partial(), "{view:?}");
        assert_eq!(view.rows.len(), 1, "{view:?}");
        let row = &view.rows[0];
        assert_eq!(row.request_id, "q1");
        assert_eq!(row.source.thread_id, "mcp:manager");
        assert_eq!(row.source.environment, "test");
        assert_eq!(row.source.project_id, "okilum");
        assert!(row.source.folder.ends_with("Dev/Areas/okilum"));
        assert!(!row.stale);
    });

    let (release, gate) = async_channel::bounded(1);
    *probe.gate.lock().unwrap() = Some(gate);
    reader.update(visual, |r| r.refresh_waiting());
    reader.update(visual, |r| r.set_now_enabled(false));
    release.try_send(()).unwrap();
    visual.run_until_parked();
    *probe.gate.lock().unwrap() = None;
    assert_eq!(asked(&t3), 1, "a disabled Now dispatches no Waiting read");
    reader.read_with(visual, |r| assert_eq!(r.waiting_view().sources, 0));

    reader.update(visual, |r| r.refresh_service_metadata());
    visual.run_until_parked();
    assert_eq!(asked(&t3), 1, "discovery with Now disabled reads nothing");
    assert_eq!(
        files(&root),
        before,
        "Now and Waiting never write to the vault"
    );
}
