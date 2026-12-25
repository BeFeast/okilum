//! #4266–#4269: a dashboard says «nothing» only after it has read its data.
//! The fake T3 fails or answers late; the vault is missing for a while.
use super::super::{ensure_t3_picker, retry_t3_picker};
use super::grove_loading_tests::{self as grove_page, changed, write, write_items};
use super::project_loading_tests as project_page;
use super::test_host::TestHost;
use super::*;
use crate::reader_project_navigation::t3_probe::{self, Installed, Probe};
use ::core::prelude::v1::test;
use gpui::{TestAppContext, VisualTestContext};
use okilum_t3::{
    GatewayError, GatewayStatus, LinkStatus, LinkedEnvironment, ServerIdentity, ThreadSummary,
};
use std::sync::Mutex;

const ORIGIN: &str = "https://t3.example.org";
const OTHER_ORIGIN: &str = "https://other.example.org";
const PAUSE: Duration = Duration::from_secs(4);

type GatewayResult<T> = Result<T, GatewayError>;
type Threads = BTreeMap<String, GatewayResult<Vec<ThreadSummary>>>;

/// Threads by project id, and by environment id for linked computers. A
/// project or computer without an entry has none.
struct FakeT3 {
    projects: Mutex<Vec<okilum_t3::Project>>,
    threads: Mutex<Threads>,
    links: Mutex<GatewayResult<Vec<LinkedEnvironment>>>,
}

impl FakeT3 {
    fn new(root: &Path, projects: &[&str]) -> Arc<Self> {
        let project = |name: &&str| {
            let folder = root.join("state/dev").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            okilum_t3::Project {
                id: (*name).into(),
                title: (*name).into(),
                workspace_root: folder.to_string_lossy().into_owned(),
                ..Default::default()
            }
        };
        Arc::new(Self {
            projects: Mutex::new(projects.iter().map(project).collect()),
            threads: Mutex::default(),
            links: Mutex::new(unsupported()),
        })
    }

    fn set(&self, owner: &str, threads: GatewayResult<Vec<ThreadSummary>>) {
        self.threads.lock().unwrap().insert(owner.into(), threads);
    }

    fn link(&self, status: LinkStatus) {
        *self.links.lock().unwrap() = Ok(vec![LinkedEnvironment {
            identity: ServerIdentity {
                environment_id: "mac".into(),
                label: "Mac".into(),
            },
            status,
            last_error: None,
        }]);
    }

    fn threads(&self, owner: &str) -> GatewayResult<Vec<ThreadSummary>> {
        let threads = self.threads.lock().unwrap();
        threads.get(owner).cloned().unwrap_or(Ok(Vec::new()))
    }
}

fn unsupported<T>() -> GatewayResult<T> {
    Err(GatewayError::Unsupported {
        tool: "t3_environment_links".into(),
    })
}

fn broken<T>() -> GatewayResult<T> {
    Err(GatewayError::Protocol("synthetic failure".into()))
}

/// A thread that asks for an answer.
fn asking(id: &str, project: &str) -> GatewayResult<Vec<ThreadSummary>> {
    Ok(vec![serde_json::from_value(serde_json::json!({
        "threadId": id, "projectId": project, "title": format!("Thread {id}"),
        "status": "waiting", "pendingRequestCount": 1, "providerInstanceId": "codex",
        "model": "synthetic", "runtimeMode": "local", "updatedAt": "2026-12-24T08:00:00Z",
    }))
    .unwrap()])
}

impl okilum_t3::ManagerGateway for FakeT3 {
    fn status(&self) -> GatewayStatus {
        GatewayStatus::Connected {
            expires_at: u64::MAX,
        }
    }
    fn server_identity(&self) -> GatewayResult<ServerIdentity> {
        Ok(ServerIdentity {
            environment_id: "here".into(),
            label: "Here".into(),
        })
    }
    fn list_projects(&self) -> GatewayResult<Vec<okilum_t3::Project>> {
        Ok(self.projects.lock().unwrap().clone())
    }
    fn list_threads(&self, project: &str) -> GatewayResult<Vec<ThreadSummary>> {
        self.threads(project)
    }
    fn linked_environments(&self) -> GatewayResult<Vec<LinkedEnvironment>> {
        self.links.lock().unwrap().clone()
    }
    fn linked_projects(&self, _: &str) -> GatewayResult<Vec<okilum_t3::Project>> {
        Ok(vec![okilum_t3::Project {
            id: "remote".into(),
            title: "remote".into(),
            workspace_root: "/srv/remote".into(),
            ..Default::default()
        }])
    }
    fn linked_threads(&self, environment: &str) -> GatewayResult<Vec<ThreadSummary>> {
        self.threads(environment)
    }
    fn read_thread(&self, _: &okilum_t3::ThreadQuery) -> GatewayResult<okilum_t3::ThreadPage> {
        broken()
    }
    fn send_message(
        &self,
        _: &okilum_t3::OutgoingMessage,
    ) -> GatewayResult<okilum_t3::SendReceipt> {
        broken()
    }
    fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
        broken()
    }
    fn capabilities(&self) -> GatewayResult<okilum_t3::Capabilities> {
        broken()
    }
    fn thread_configuration(&self, _: &str) -> GatewayResult<okilum_t3::ThreadConfiguration> {
        broken()
    }
    fn configure_model(
        &self,
        _: &str,
        _: &okilum_t3::ModelSelection,
    ) -> GatewayResult<okilum_t3::ThreadConfiguration> {
        broken()
    }
}

fn choose(state: &Path, origin: &str) {
    let origin = serde_json::to_string(origin).unwrap();
    std::fs::write(state.join("t3-last-origin.json"), origin).unwrap();
}

/// Connects the open dashboard to `t3`; none of its reads has finished.
fn connect(
    view: &Entity<TestHost>,
    t3: &Arc<FakeT3>,
    state: &Path,
    cx: &mut VisualTestContext,
) -> Installed {
    let installed = t3_probe::install(Arc::new(Probe {
        gateway: Some(t3.clone()),
        ..Default::default()
    }));
    choose(state, ORIGIN);
    view.update(cx, |host, cx| {
        host.state = Some(state.to_path_buf());
        host.navigation.dashboard_visible = true;
        // The page stays open while T3's own project list comes and goes.
        let entries = std::mem::take(&mut host.navigation.t3.entries);
        host.navigation.t3.vault_dashboard = entries.into_iter().next();
        ensure_t3_picker(host, cx);
    });
    installed
}

/// Every state the vault's cards go through until nothing is left to run.
fn states(view: &Entity<TestHost>, cx: &mut VisualTestContext) -> Vec<[Vec<&'static str>; 3]> {
    let mut states = vec![grove_page::shown(view, cx)];
    while cx.executor().tick() {
        let next = grove_page::shown(view, cx);
        if states.last() != Some(&next) {
            states.push(next);
        }
    }
    states
}

/// Looks for linked computers now. Advancing the clock would run the whole
/// scan before [`states`] can watch it.
fn rescan(view: &Entity<TestHost>, cx: &mut VisualTestContext) {
    view.update(cx, |host, _| assert!(host.navigation.t3.retry_linked()));
}

fn has(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn all(state: &'static str) -> [Vec<&'static str>; 3] {
    [vec![state], vec![state], vec![state]]
}

struct Dirs {
    vault: tempfile::TempDir,
    state: tempfile::TempDir,
}

fn dirs() -> Dirs {
    Dirs {
        vault: tempfile::tempdir().unwrap(),
        state: tempfile::tempdir().unwrap(),
    }
}

#[gpui::test]
async fn start4266_a_normal_start_ends_empty_only_after_the_read(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &["demo"]);
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    let states = states(&view, cx);
    assert_eq!(states.first(), Some(&all("loading")), "{states:?}");
    assert_eq!(states.last(), Some(&all("empty")), "{states:?}");
}

#[gpui::test]
async fn reconnect4266_known_rows_stay_until_the_threads_are_read(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &["demo"]);
    t3.set("demo", asking("t-ask", "demo"));
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    let read = [vec!["rows"], vec!["empty"], vec!["empty"]];
    assert_eq!(grove_page::shown(&view, cx), read);

    view.update(cx, retry_t3_picker);
    let seen = states(&view, cx);
    assert!(seen.iter().all(|cards| cards[0] == ["rows"]), "{seen:?}");
    assert_eq!(seen[0][1], ["loading"], "{seen:?}");
    assert_eq!(seen.last(), Some(&read), "{seen:?}");

    // Answered meanwhile: the row goes with the new read, not before it.
    t3.set("demo", Ok(Vec::new()));
    view.update(cx, retry_t3_picker);
    let seen = states(&view, cx);
    assert_eq!(seen[0][0], ["rows"], "{seen:?}");
    assert_eq!(seen.last(), Some(&all("empty")), "{seen:?}");
}

#[gpui::test]
async fn reconnect4266_rows_of_a_linked_computer_stay(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &[]);
    t3.link(LinkStatus::Reachable);
    t3.set("mac", asking("t-mac", "remote"));
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    let read = [vec!["rows"], vec!["empty"], vec!["empty"]];
    assert_eq!(grove_page::shown(&view, cx), read);

    view.update(cx, retry_t3_picker);
    let seen = states(&view, cx);
    assert!(seen.iter().all(|cards| cards[0] == ["rows"]), "{seen:?}");
    assert_eq!(seen[0][1], ["loading"], "{seen:?}");
    assert_eq!(seen.last(), Some(&read), "{seen:?}");
}

#[gpui::test]
async fn reconnect4266_another_server_shows_no_old_rows(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &["demo"]);
    t3.set("demo", asking("t-ask", "demo"));
    t3.link(LinkStatus::Reachable);
    t3.set("mac", asking("t-mac", "remote"));
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx)[0], ["rows"]);

    t3.set("demo", Ok(Vec::new()));
    t3.set("mac", Ok(Vec::new()));
    choose(dirs.state.path(), OTHER_ORIGIN);
    cx.update(|_, cx| {
        cx.set_global(reader_t3_settings::Connection {
            origin: Some(OTHER_ORIGIN.into()),
        })
    });
    let seen = states(&view, cx);
    assert!(seen.iter().all(|cards| cards[0] != ["rows"]), "{seen:?}");
    assert_eq!(seen[0], all("loading"), "{seen:?}");
    assert_eq!(seen.last(), Some(&all("empty")), "{seen:?}");
}

#[gpui::test]
async fn reconnect4266_no_chosen_server_has_nothing_to_read(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &["demo"]);
    t3.set("demo", asking("t-ask", "demo"));
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx)[0], ["rows"]);

    std::fs::remove_file(dirs.state.path().join("t3-last-origin.json")).unwrap();
    view.update(cx, retry_t3_picker);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), all("empty"));
}

#[gpui::test]
async fn threads4267_a_failed_project_is_named_and_hides_no_other(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &["demo", "other"]);
    t3.set("demo", broken());
    t3.set("other", asking("t-ask", "other"));
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    assert_eq!(
        grove_page::shown(&view, cx),
        [vec!["rows"], vec!["failed"], vec!["failed"]]
    );
    assert!(has("Нужно от меня: failed more", cx));
    assert!(has(
        "t3 failure: demo: unexpected answer from T3: synthetic failure",
        cx
    ));
}

#[gpui::test]
async fn threads4267_the_page_of_a_failed_project_says_so(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &["demo", "other"]);
    t3.set("demo", asking("t-ask", "demo"));
    t3.set("other", broken());
    let (view, cx) = project_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    // Control: the failure of another project is not this page's.
    let notes = vec!["empty"];
    let asked = [vec![], vec!["empty"], notes.clone()];
    assert_eq!(project_page::shown(&view, cx), asked);

    t3.set("demo", broken());
    view.update(cx, retry_t3_picker);
    cx.run_until_parked();
    let failed = [vec!["failed"], vec!["failed"], notes];
    assert_eq!(project_page::shown(&view, cx), failed);
    view.update(cx, |host, _| {
        let t3 = &host.navigation.t3;
        assert!(t3.threads.contains_key("t-ask"), "the known row stays");
        assert!(t3.thread_error(t3.active_entry().unwrap()).is_some());
    });

    t3.set("demo", Ok(Vec::new()));
    view.update(cx, retry_t3_picker);
    cx.run_until_parked();
    assert_eq!(project_page::shown(&view, cx), all("empty"));
}

#[gpui::test]
async fn linked4268_a_failed_first_discovery_is_not_nothing(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &[]);
    *t3.links.lock().unwrap() = broken();
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), all("failed"));

    // Control: a T3 without environment links has none to read.
    *t3.links.lock().unwrap() = unsupported();
    cx.executor().advance_clock(PAUSE);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), all("empty"));
}

#[gpui::test]
async fn linked4268_a_late_computer_loads_before_it_counts(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &[]);
    *t3.links.lock().unwrap() = Ok(Vec::new());
    t3.set("mac", asking("t-mac", "remote"));
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), all("empty"));

    let first = |seen: Vec<[Vec<&'static str>; 3]>| {
        let mut first: Vec<_> = seen.into_iter().map(|[first, ..]| first[0]).collect();
        first.dedup();
        first
    };
    t3.link(LinkStatus::Unreachable);
    rescan(&view, cx);
    assert_eq!(first(states(&view, cx)).last(), Some(&"failed"));

    // It answers again: loading, not «nothing», until its threads are in.
    t3.link(LinkStatus::Reachable);
    rescan(&view, cx);
    assert_eq!(first(states(&view, cx)), ["failed", "loading", "rows"]);

    // It fails once more: its row stays, next to the failure.
    t3.link(LinkStatus::Unreachable);
    cx.executor().advance_clock(PAUSE);
    cx.run_until_parked();
    assert_eq!(
        grove_page::shown(&view, cx),
        [vec!["rows"], vec!["failed"], vec!["failed"]]
    );
    assert!(has("t3 failure: Mac: Machine unreachable", cx));
}

#[gpui::test]
async fn linked4268_a_new_computer_loads_before_it_counts(cx: &mut TestAppContext) {
    let dirs = dirs();
    let t3 = FakeT3::new(dirs.vault.path(), &[]);
    *t3.links.lock().unwrap() = Ok(Vec::new());
    let (view, cx) = grove_page::open(cx, dirs.vault.path());
    let _probe = connect(&view, &t3, dirs.state.path(), cx);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), all("empty"));

    t3.link(LinkStatus::Reachable);
    rescan(&view, cx);
    let mut seen = states(&view, cx);
    seen.retain(|cards| cards[0] == cards[1]);
    assert_eq!(seen, [all("empty"), all("loading"), all("empty")]);
}

const FAILED: [&[&str]; 3] = [&["rows"], &["failed"], &["failed"]];
const READ: [&[&str]; 3] = [&["rows"], &["empty"], &["rows"]];

/// The Пульт of a vault on a share that is not there yet.
fn open_share<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<TestHost>, &'a mut VisualTestContext) {
    let (view, cx) = grove_page::open(cx, root);
    view.update(cx, |host, _| host.navigation.dashboard_visible = true);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), FAILED);
    (view, cx)
}

fn wait(pause: Duration, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(pause);
    cx.run_until_parked();
}

#[gpui::test]
async fn vault4269_a_share_that_returns_unchanged_is_read(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let share = temp.path().join("share");
    let (view, cx) = open_share(cx, &share);
    // Still away: the pauses grow, the failure stays named.
    wait(PAUSE, cx);
    wait(PAUSE * 2, cx);
    assert_eq!(grove_page::shown(&view, cx), FAILED);

    write_items(&share);
    wait(PAUSE, cx);
    assert_eq!(grove_page::shown(&view, cx), FAILED, "a pause, not a poll");
    wait(PAUSE * 3, cx);
    assert_eq!(grove_page::shown(&view, cx), READ);

    // Away again: the known rows stay next to the failure, and come back.
    let away = temp.path().join("away");
    std::fs::rename(&share, &away).unwrap();
    view.update(cx, |host, cx| {
        sync_t3_dashboard_vault(host, Some(&changed(grove_page::LOG)), cx)
    });
    cx.run_until_parked();
    let kept: [&[&str]; 3] = [&["rows"], &["failed"], &["rows"]];
    assert_eq!(grove_page::shown(&view, cx), kept);
    std::fs::rename(&away, &share).unwrap();
    wait(PAUSE, cx);
    assert_eq!(grove_page::shown(&view, cx), READ);
}

#[gpui::test]
async fn vault4269_a_closed_dashboard_reads_nothing(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let share = temp.path().join("share");
    let (view, cx) = open_share(cx, &share);
    view.update(cx, |host, _| host.navigation.dashboard_visible = false);
    write_items(&share);
    for _ in 0..20 {
        wait(PAUSE, cx);
    }
    assert_eq!(grove_page::shown(&view, cx), FAILED);
    show(&view, true, cx);
    wait(PAUSE, cx);
    assert_eq!(grove_page::shown(&view, cx), READ);
}

/// Shows or hides the dashboard as the Reader does: it notifies.
fn show(view: &Entity<TestHost>, visible: bool, cx: &mut VisualTestContext) {
    view.update(cx, |host, cx| {
        host.navigation.dashboard_visible = visible;
        cx.notify();
    });
}

/// Whether a timer is running, after those that were dropped have expired. The
/// clock of the day plan is one more, so the test drops that one.
fn has_timer(cx: &mut VisualTestContext) -> bool {
    wait(Duration::from_secs(60), cx);
    cx.dispatcher.advance_clock_to_next_timer()
}

#[gpui::test]
async fn vault4316_a_hidden_dashboard_has_no_timer(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let share = temp.path().join("share");
    let (view, cx) = open_share(cx, &share);
    view.update(cx, |host, _| {
        host.navigation.t3.dashboard.life_today_clock = None
    });
    wait(Duration::from_secs(25 * 60 * 60), cx);
    assert!(has_timer(cx), "control: a shown dashboard retries");
    show(&view, false, cx);
    assert!(!has_timer(cx), "hidden");
    // A read that fails while the dashboard is hidden starts none either.
    view.update(cx, |host, cx| {
        sync_t3_dashboard_vault(host, Some(&changed(grove_page::LOG)), cx)
    });
    assert!(!has_timer(cx), "hidden, after another failed read");

    // Shown again and still unread: at once, and then after a pause.
    show(&view, true, cx);
    assert!(has_timer(cx), "shown, still unread");
    show(&view, false, cx);
    write_items(&share);
    assert!(!has_timer(cx), "hidden again");
    assert_eq!(grove_page::shown(&view, cx), FAILED);
    show(&view, true, cx);
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), READ, "no pause");
    assert!(!has_timer(cx), "everything is read");
}

#[gpui::test]
async fn vault4269_retry_reads_the_vault(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let share = temp.path().join("share");
    let (view, cx) = open_share(cx, &share);
    write_items(&share);
    view.update(cx, |host, cx| {
        // The vault's Пульт shows under the id of its T3 project.
        let t3 = &mut host.navigation.t3;
        let mut own = t3.entries[0].clone();
        own.id = super::super::VAULT_DASHBOARD_ID.into();
        t3.vault_dashboard = Some(own);
        t3.active_vault_dashboard = true;
        // No T3 is chosen here, so that project goes; the Пульт stays.
        retry_t3_picker(host, cx)
    });
    cx.run_until_parked();
    assert_eq!(grove_page::shown(&view, cx), READ);
}

#[gpui::test]
async fn vault4269_a_failed_queue_read_is_tried_again(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    let state = okilum_core::project_template::STATE_PATH;
    write(vault.path(), state, "{");
    let (view, cx) = grove_page::open(cx, vault.path());
    view.update(cx, |host, _| host.navigation.dashboard_visible = true);
    cx.run_until_parked();
    grove_page::shown(&view, cx);
    assert!(has("grove-queue-error", cx));

    std::fs::remove_file(vault.path().join(state)).unwrap();
    wait(PAUSE, cx);
    assert_eq!(grove_page::shown(&view, cx), all("empty"));
    assert!(!has("grove-queue-error", cx));
}
