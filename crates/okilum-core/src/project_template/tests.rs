use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

fn manifest(source: &str) -> Value {
    serde_yaml::from_str(source).unwrap()
}

/// A T3 double that counts every network call. It has no way to start a
/// model run: creation is empty, messages carry a fixed request id.
#[derive(Default)]
struct FakeT3 {
    scope: Mutex<String>,
    created: Mutex<Vec<(String, String)>>,
    /// request id -> thread id, as T3 deduplicates by clientRequestId.
    threads: Mutex<BTreeMap<String, String>>,
    sent: Mutex<Vec<(String, String, String)>>,
    delivered: Mutex<BTreeMap<String, usize>>,
    fail_create_once: AtomicUsize,
    fail_send_once: AtomicUsize,
    next: AtomicUsize,
}

impl FakeT3 {
    fn new() -> Self {
        let fake = Self::default();
        *fake.scope.lock().unwrap() = "scope-a".into();
        fake
    }
    fn creates(&self) -> usize {
        self.created.lock().unwrap().len()
    }
    fn distinct_threads(&self) -> usize {
        self.threads.lock().unwrap().len()
    }
}

impl SessionCreator for FakeT3 {
    fn scope(&self) -> Result<String> {
        Ok(self.scope.lock().unwrap().clone())
    }
    fn create_empty_session(&self, title: &str, request_id: &str, scope: &str) -> Result<String> {
        assert_eq!(scope, *self.scope.lock().unwrap());
        self.created
            .lock()
            .unwrap()
            .push((title.into(), request_id.into()));
        let thread = self
            .threads
            .lock()
            .unwrap()
            .entry(request_id.into())
            .or_insert_with(|| format!("thread-{}", self.next.fetch_add(1, Ordering::SeqCst)))
            .clone();
        if self
            .fail_create_once
            .compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            bail!("connection dropped after T3 created the thread");
        }
        Ok(thread)
    }
}

impl SessionMessenger for FakeT3 {
    fn send(&self, thread_id: &str, text: &str, client_request_id: &str) -> Result<()> {
        self.sent
            .lock()
            .unwrap()
            .push((thread_id.into(), text.into(), client_request_id.into()));
        *self
            .delivered
            .lock()
            .unwrap()
            .entry(client_request_id.into())
            .or_default() += 1;
        if self
            .fail_send_once
            .compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            bail!("reply lost");
        }
        Ok(())
    }
}

const OK_PLAYER: &str = r#"
project_id: 6f1c2b7e-ok-player
slug: ok-player
display_name: OK Player
t3:
  manager:
    project_id: p-ok
    thread_id: manager-thread
template:
  kind: project-v1
  create_missing: true
  bugs_ideas: { thread_id: bugs-thread }
  directions:
    - { id: mac, label: Mac, thread_id: mac-thread }
    - { id: linux, label: Linux }
"#;

fn ok_player() -> Template {
    Template::resolve("ok-player", Some(&manifest(OK_PLAYER)), None)
        .unwrap()
        .unwrap()
}

#[test]
fn template_reads_stable_ids_and_ignores_projects_without_opt_in() {
    let template = ok_player();
    assert_eq!(template.project_key, "6f1c2b7e-ok-player");
    assert_eq!(
        template.manifest_thread(&Role::Manager),
        Some("manager-thread")
    );
    assert_eq!(
        template.manifest_thread(&Role::BugsIdeas),
        Some("bugs-thread")
    );
    assert_eq!(
        template.manifest_thread(&Role::Direction("mac".into())),
        Some("mac-thread")
    );
    assert_eq!(
        template.manifest_thread(&Role::Direction("linux".into())),
        None
    );
    assert_eq!(
        template.roles(),
        vec![
            Role::Manager,
            Role::BugsIdeas,
            Role::Direction("mac".into()),
            Role::Direction("linux".into())
        ]
    );
    // No mass migration: an ordinary project has no template.
    let other = manifest("slug: okilum\nt3:\n  manager:\n    thread_id: m\n");
    assert_eq!(
        Template::resolve("okilum", Some(&other), None).unwrap(),
        None
    );
    assert_eq!(Template::resolve("hedroom", None, None).unwrap(), None);
    // The pilot without a manifest table gets its Mac and Linux owners, unbound.
    let pilot = Template::resolve("ok-player", None, None).unwrap().unwrap();
    assert_eq!(pilot.directions.len(), 2);
    assert!(pilot
        .roles()
        .iter()
        .all(|r| pilot.manifest_thread(r).is_none()));
}

#[test]
fn template_rejects_invalid_and_surfaces_ambiguous_bindings() {
    let twice = manifest(
        "slug: x\nt3: {manager: {thread_id: same}}\ntemplate: {kind: project-v1, bugs_ideas: {thread_id: same}}\n",
    );
    let template = Template::resolve("x", Some(&twice), None).unwrap().unwrap();
    let state = tempfile::tempdir().unwrap();
    let resolved = resolve_bindings(&template, state.path()).unwrap();
    assert!(matches!(&resolved[0].binding, Binding::Conflict(why) if why.contains("same session")));
    assert!(matches!(&resolved[1].binding, Binding::Conflict(_)));
    assert!(matches!(
        route_enter(&resolved, &View::Overview, "hi"),
        Err(RouteError::Conflict(_))
    ));
    let kind = manifest("template: {kind: project-v9}\n");
    assert!(Template::resolve("x", Some(&kind), None).is_err());
    let dup = manifest("template: {kind: project-v1, directions: [{id: mac}, {id: mac}]}\n");
    assert!(Template::resolve("x", Some(&dup), None).is_err());
    let spaced = manifest("template: {kind: project-v1, bugs_ideas: {thread_id: 'a b'}}\n");
    assert!(Template::resolve("x", Some(&spaced), None).is_err());
}

/// The pilot's real topology with synthetic IDs: the Manager lives in
/// another T3 project and also owns Linux; Mac was rotated; Bugs & Ideas is
/// shared; nothing names research threads by direction.
const PILOT_MANIFEST: &str = r#"
project_id: 00000000-0000-4000-8000-0000000000aa
slug: ok-player
t3:
  manager:
    project_id: 00000000-0000-4000-8000-0000000000bb
"#;
const PILOT_MAPPING: &str = r#"
title: OK Player
manager_thread: "thread:delegated-task:synthetic-manager"
bugs_ideas_thread: "mcp:launch:synthetic-bugs"
directions:
  mac:
    title: Player on the Mac (long display text)
    owner_thread: "mcp:rot:synthetic-mac-successor"
  linux:
    title: Linux beta and merge queue
    owner_thread: "thread:delegated-task:synthetic-manager"
"#;

#[test]
fn pilot_topology_resolves_shared_cross_project_and_rotated_sessions() {
    let state = tempfile::tempdir().unwrap();
    let mut template = Template::resolve(
        "ok-player",
        Some(&manifest(PILOT_MANIFEST)),
        Some(&manifest(PILOT_MAPPING)),
    )
    .unwrap()
    .unwrap();
    assert!(!template.create_missing, "the pilot never creates sessions");
    assert_eq!(template.display_name, "OK Player");
    assert_eq!(template.label(&Role::Direction("mac".into())), "Mac");
    // Rotation is recorded by the successor; a device that knew the old
    // session follows the successor instead of conflicting.
    template.directions[0]
        .owner
        .as_mut()
        .unwrap()
        .previous
        .push("synthetic-mac-before-rotation".into());
    let dir = template.state_dir(state.path());
    Ledger {
        bound: [(
            "direction:mac".to_owned(),
            "synthetic-mac-before-rotation".to_owned(),
        )]
        .into(),
        intents: BTreeMap::new(),
    }
    .write(&dir)
    .unwrap();
    let t3 = FakeT3::new();
    let resolved = ensure_bindings(&template, state.path(), &t3).unwrap();
    assert_eq!(t3.creates(), 0, "open is reuse-only");
    assert!(
        t3.sent.lock().unwrap().is_empty(),
        "no send, no model start"
    );
    let target = |view: View| match route_enter(&resolved, &view, "x").unwrap() {
        EnterRoute::Send { thread_id, .. } | EnterRoute::SaveAndDiscuss { thread_id } => thread_id,
    };
    let routes = [
        target(View::Overview),
        target(View::Direction("linux".into())),
        target(View::Direction("mac".into())),
        target(View::BugsIdeas),
    ];
    assert_eq!(
        routes,
        [
            "thread:delegated-task:synthetic-manager".to_owned(),
            "thread:delegated-task:synthetic-manager".to_owned(),
            "mcp:rot:synthetic-mac-successor".to_owned(),
            "mcp:launch:synthetic-bugs".to_owned(),
        ]
    );
    let distinct: std::collections::BTreeSet<_> = routes.iter().collect();
    assert_eq!(distinct.len(), 3, "four Enter routes, three sessions");
    // The Manager's project is not the project's own; only the explicit
    // manifest project is recorded, nothing is scanned.
    assert_eq!(
        template.manager.as_ref().unwrap().t3_project_id,
        None,
        "the mapping thread wins over the manifest's project-only manager"
    );
    // Reopen in another order: same routes, still nothing created.
    for _ in 0..2 {
        assert_eq!(
            ensure_bindings(&template, state.path(), &t3).unwrap(),
            resolved
        );
    }
    assert_eq!(t3.creates(), 0);
}

#[test]
fn unknown_pilot_bindings_stay_unresolved_without_creation() {
    let state = tempfile::tempdir().unwrap();
    let mapping = manifest("manager_thread: m\ndirections: {mac: {owner_thread: mac}}\n");
    let template = Template::resolve("ok-player", None, Some(&mapping))
        .unwrap()
        .unwrap();
    let t3 = FakeT3::new();
    let resolved = ensure_bindings(&template, state.path(), &t3).unwrap();
    assert_eq!(
        t3.creates(),
        0,
        "a session may exist that this device does not know"
    );
    assert_eq!(resolved[1].binding, Binding::Missing);
    assert_eq!(resolved[3].binding, Binding::Missing, "Linux has no owner");
    assert_eq!(
        route_enter(&resolved, &View::BugsIdeas, "idea"),
        Err(RouteError::Unbound(Role::BugsIdeas))
    );
    // A manifest that disagrees with the mapping is a conflict, not a pick.
    let disagree = manifest("t3: {manager: {thread_id: other}}\n");
    let template = Template::resolve("ok-player", Some(&disagree), Some(&mapping))
        .unwrap()
        .unwrap();
    let resolved = resolve_bindings(&template, state.path()).unwrap();
    assert!(matches!(&resolved[0].binding, Binding::Conflict(why) if why.contains("mapping")));
}

#[test]
fn resolution_never_reads_titles_and_reuses_bound_sessions() {
    let state = tempfile::tempdir().unwrap();
    let mut template = ok_player();
    // A display name that looks like another project's must not matter.
    template.display_name = "Okilum".into();
    let t3 = FakeT3::new();
    let resolved = ensure_bindings(&template, state.path(), &t3).unwrap();
    // Only Linux lacked a stable id: exactly one empty session.
    assert_eq!(t3.creates(), 1);
    assert!(
        t3.sent.lock().unwrap().is_empty(),
        "no message, no model run"
    );
    let linux = resolved
        .iter()
        .find(|r| r.role == Role::Direction("linux".into()))
        .unwrap();
    assert_eq!(
        linux.binding,
        Binding::Bound {
            thread_id: "thread-0".into(),
            source: Source::Ledger
        }
    );
    let manager = &resolved[0];
    assert_eq!(
        manager.binding,
        Binding::Bound {
            thread_id: "manager-thread".into(),
            source: Source::Manifest
        }
    );
    // Retry, reopen, rotation of the window: nothing more is created.
    for _ in 0..3 {
        assert_eq!(
            ensure_bindings(&template, state.path(), &t3).unwrap(),
            resolved
        );
    }
    assert_eq!(t3.creates(), 1);
    assert_eq!(resolve_bindings(&template, state.path()).unwrap(), resolved);
}

fn new_project() -> Template {
    let source = "slug: fresh\ntemplate:\n  kind: project-v1\n  create_missing: true\n  directions: [{id: mac, label: Mac}, {id: linux, label: Linux}]\n";
    Template::resolve("fresh", Some(&manifest(source)), None)
        .unwrap()
        .unwrap()
}

#[test]
fn a_missing_manifest_field_does_not_duplicate_a_known_session() {
    let state = tempfile::tempdir().unwrap();
    let t3 = FakeT3::new();
    let fresh = new_project();
    let first = ensure_bindings(&fresh, state.path(), &t3).unwrap();
    assert_eq!(
        t3.creates(),
        3,
        "Bugs & Ideas, Mac, Linux; never the Manager"
    );
    assert_eq!(
        first[0].binding,
        Binding::Missing,
        "Manager is bound only by the manifest"
    );
    // The manifest still lacks the fields; the known sessions are reused.
    let again = ensure_bindings(&fresh, state.path(), &t3).unwrap();
    assert_eq!(again, first);
    assert_eq!(t3.creates(), 3);
    // Later the manifest names the same thread: still one session.
    let bugs = first[1].binding.thread_id().unwrap().to_owned();
    let mut bound = fresh.clone();
    bound.bugs_ideas = Some(SessionRef {
        thread_id: bugs.clone(),
        t3_project_id: None,
        previous: Vec::new(),
    });
    let resolved = ensure_bindings(&bound, state.path(), &t3).unwrap();
    assert_eq!(resolved[1].binding.thread_id(), Some(bugs.as_str()));
    assert_eq!(t3.creates(), 3);
    // A manifest that names another thread is a visible conflict, not a pick.
    bound.bugs_ideas.as_mut().unwrap().thread_id = "someone-else".into();
    let conflict = ensure_bindings(&bound, state.path(), &t3).unwrap();
    assert!(matches!(conflict[1].binding, Binding::Conflict(_)));
    assert_eq!(t3.creates(), 3);
}

#[test]
fn lost_creation_reply_retries_with_the_same_request_id() {
    let state = tempfile::tempdir().unwrap();
    let t3 = FakeT3::new();
    let mut template = ok_player();
    template.directions.truncate(1); // only Bugs & Ideas would be missing
    template.bugs_ideas = None;
    t3.fail_create_once.store(1, Ordering::SeqCst);
    assert!(ensure_bindings(&template, state.path(), &t3).is_err());
    let pending = resolve_bindings(&template, state.path()).unwrap();
    assert!(matches!(pending[1].binding, Binding::Pending { .. }));
    let resolved = ensure_bindings(&template, state.path(), &t3).unwrap();
    let created = t3.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0].1, created[1].1, "same clientRequestId on retry");
    assert_eq!(t3.distinct_threads(), 1);
    assert_eq!(resolved[1].binding.thread_id(), Some("thread-0"));
}

#[test]
fn rotated_credentials_never_recreate_a_pending_session() {
    let state = tempfile::tempdir().unwrap();
    let t3 = FakeT3::new();
    let mut template = ok_player();
    template.directions.truncate(1);
    template.bugs_ideas = None;
    t3.fail_create_once.store(1, Ordering::SeqCst);
    assert!(ensure_bindings(&template, state.path(), &t3).is_err());
    *t3.scope.lock().unwrap() = "scope-b".into();
    let resolved = ensure_bindings(&template, state.path(), &t3).unwrap();
    assert_eq!(t3.creates(), 1, "no second launch under another credential");
    assert!(
        matches!(&resolved[1].binding, Binding::Conflict(why) if why.contains("sign-in changed"))
    );
}

#[test]
fn concurrent_opens_create_each_session_once() {
    let state = Arc::new(tempfile::tempdir().unwrap());
    let t3 = Arc::new(FakeT3::new());
    let pilot = new_project();
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (state, t3, pilot) = (state.clone(), t3.clone(), pilot.clone());
            std::thread::spawn(move || ensure_bindings(&pilot, state.path(), &*t3).unwrap())
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(t3.creates(), 3);
    assert!(results.windows(2).all(|w| w[0] == w[1]));
}

#[test]
fn enter_routes_by_view_and_never_starts_execution() {
    let state = tempfile::tempdir().unwrap();
    let template = ok_player();
    let resolved = resolve_bindings(&template, state.path()).unwrap();
    assert_eq!(
        route_enter(&resolved, &View::Overview, "status?"),
        Ok(EnterRoute::Send {
            role: Role::Manager,
            thread_id: "manager-thread".into()
        })
    );
    assert_eq!(
        route_enter(&resolved, &View::Direction("mac".into()), "build it"),
        Ok(EnterRoute::Send {
            role: Role::Direction("mac".into()),
            thread_id: "mac-thread".into()
        })
    );
    assert_eq!(
        route_enter(&resolved, &View::BugsIdeas, "crash on resume"),
        Ok(EnterRoute::SaveAndDiscuss {
            thread_id: "bugs-thread".into()
        })
    );
    // Linux has no stable id yet: nothing is guessed.
    assert_eq!(
        route_enter(&resolved, &View::Direction("linux".into()), "x"),
        Err(RouteError::Unbound(Role::Direction("linux".into())))
    );
    assert_eq!(
        route_enter(&resolved, &View::Direction("windows".into()), "x"),
        Err(RouteError::UnknownDirection("windows".into()))
    );
    assert_eq!(
        route_enter(&resolved, &View::Overview, "  \n"),
        Err(RouteError::Empty)
    );
    // Even text that reads like a command only reaches a session.
    for view in [
        View::Overview,
        View::BugsIdeas,
        View::Direction("mac".into()),
    ] {
        let route = route_enter(&resolved, &view, "В работу: implement it now").unwrap();
        assert!(matches!(
            route,
            EnterRoute::Send { .. } | EnterRoute::SaveAndDiscuss { .. }
        ));
    }
    let queue = tempfile::tempdir().unwrap();
    assert!(WorkQueue::at(queue.path())
        .entries(&template)
        .unwrap()
        .is_empty());
}

#[test]
fn bugs_and_ideas_save_once_and_discuss_once() {
    let state = tempfile::tempdir().unwrap();
    let template = ok_player();
    let store = BugsIdeas::open(&template, state.path());
    let t3 = FakeT3::new();
    let entry = store.save("bug-1", "crash on resume").unwrap();
    assert_eq!(store.save("bug-1", "crash on resume").unwrap(), entry);
    assert!(store.save("bug-1", "other text").is_err());
    t3.fail_send_once.store(1, Ordering::SeqCst);
    assert!(store.discuss(&entry, "bugs-thread", &t3).is_err());
    let discussed = store.discuss(&entry, "bugs-thread", &t3).unwrap();
    assert_eq!(discussed.discussed_in.as_deref(), Some("bugs-thread"));
    store.discuss(&entry, "bugs-thread", &t3).unwrap();
    let sent = t3.sent.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        2,
        "one retry after the lost reply, then nothing"
    );
    assert_eq!(
        sent[0].2, sent[1].2,
        "the retry reuses the client request id"
    );
    assert_eq!(store.entries().unwrap(), vec![discussed]);
    assert_eq!(t3.creates(), 0, "discussion never creates a session");
}

#[test]
fn research_dispatches_one_session_per_operation() {
    let state = tempfile::tempdir().unwrap();
    let template = ok_player();
    let journal = ResearchJournal::open(&template, state.path());
    let t3 = FakeT3::new();
    t3.fail_create_once.store(1, Ordering::SeqCst);
    assert!(journal
        .dispatch("research-1", "Codec", "Why does AV1 stutter?", &t3)
        .is_err());
    let record = journal
        .dispatch("research-1", "Codec", "Why does AV1 stutter?", &t3)
        .unwrap();
    for _ in 0..3 {
        assert_eq!(
            journal
                .dispatch("research-1", "Codec", "Why does AV1 stutter?", &t3)
                .unwrap(),
            record
        );
    }
    assert_eq!(t3.distinct_threads(), 1);
    let created = t3.created.lock().unwrap().clone();
    assert!(created.iter().all(|(_, id)| id == "research-1"));
    assert_eq!(t3.sent.lock().unwrap().len(), 1);
    assert!(t3.sent.lock().unwrap()[0].1.starts_with(RESEARCH_PREFIX));
    assert!(journal
        .dispatch("research-1", "Codec", "another question", &t3)
        .is_err());
    // A second request is a second session.
    journal.dispatch("research-2", "Other", "Q2", &t3).unwrap();
    assert_eq!(t3.distinct_threads(), 2);
    assert_eq!(journal.records().unwrap().len(), 2);
}

#[test]
fn research_after_rotation_is_not_relaunched() {
    let state = tempfile::tempdir().unwrap();
    let template = ok_player();
    let journal = ResearchJournal::open(&template, state.path());
    let t3 = FakeT3::new();
    // Crash after retaining the intent, before T3 answered.
    t3.fail_create_once.store(1, Ordering::SeqCst);
    assert!(journal.dispatch("r", "t", "q", &t3).is_err());
    *t3.scope.lock().unwrap() = "scope-b".into();
    let error = journal
        .dispatch("r", "t", "q", &t3)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Nothing was launched"), "{error}");
    assert_eq!(t3.creates(), 1);
}

fn launch_vault() -> tempfile::TempDir {
    let vault = tempfile::tempdir().unwrap();
    fs::create_dir_all(vault.path().join("state/dev/launch/ops")).unwrap();
    vault
}

fn to_work<'a>(op: &'a str, prompt: &'a str) -> ToWork<'a> {
    ToWork {
        operation_id: op,
        direction: Some("macos"),
        t3_project_id: "p-ok",
        parent_thread_id: Some("mac-thread"),
        prompt,
        source_ref: Some("bugs-ideas/bug-1"),
    }
}

#[test]
fn to_work_writes_one_launch_request_per_operation() {
    let plain = tempfile::tempdir().unwrap();
    assert!(WorkQueue::in_vault(plain.path())
        .enqueue(&ok_player(), &to_work("work-0", "x"))
        .is_err());
    assert!(!plain.path().join("state").exists(), "no queue is invented");
    let vault = launch_vault();
    let template = ok_player();
    let queue = WorkQueue::in_vault(vault.path());
    let (request, created) = queue
        .enqueue(
            &template,
            &to_work("work-1", "Fix crash on resume\nDetails"),
        )
        .unwrap();
    assert!(created);
    for _ in 0..3 {
        let (again, created) = queue
            .enqueue(
                &template,
                &to_work("work-1", "Fix crash on resume\nDetails"),
            )
            .unwrap();
        assert!(!created);
        assert_eq!(again, request);
    }
    assert!(queue
        .enqueue(&template, &to_work("work-1", "something else"))
        .is_err());
    let dir = vault.path().join(QUEUE_DIR).join("requests");
    let files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(files, vec!["work-1.json".to_owned()], "no temp file left");
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("work-1.json")).unwrap()).unwrap();
    assert_eq!(json["schema"], "launch-queue-request/v1");
    assert_eq!(json["action"], "to_work");
    assert_eq!(json["trigger"], "explicit_button");
    assert_eq!(json["project"], "ok-player");
    assert_eq!(json["direction"], "macos");
    assert_eq!(json["t3_project_id"], "p-ok");
    assert_eq!(json["parent_thread_id"], "mac-thread");
    assert_eq!(json["title"], "Fix crash on resume");
    assert_eq!(json["role"], "implementation");
    assert_eq!(json["kind"], "code");
    assert_eq!(json["tier"], "strong");
    assert_eq!(json["risk"], "normal");
    assert!(json["model_selection"].is_null());
    assert!(json["created_at"].as_str().unwrap().ends_with('Z'));
    let entries = queue.entries(&template).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, "queued");
    // Stop is a separate marker; the request is never rewritten.
    queue.stop("work-1").unwrap();
    queue.stop("work-1").unwrap();
    assert!(dir.join("work-1.stop").exists());
    assert_eq!(
        fs::read(dir.join("work-1.json")).unwrap(),
        serde_json::to_vec_pretty(&request).unwrap()
    );
}

#[test]
fn concurrent_to_work_clicks_make_one_request() {
    let vault = Arc::new(launch_vault());
    let template = ok_player();
    let created: usize = (0..8)
        .map(|_| {
            let (vault, template) = (vault.clone(), template.clone());
            std::thread::spawn(move || {
                WorkQueue::in_vault(vault.path())
                    .enqueue(&template, &to_work("work-race", "do it"))
                    .unwrap()
                    .1
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap() as usize)
        .sum();
    assert_eq!(created, 1);
}

#[test]
fn queue_merges_launch_state_by_operation_id() {
    let vault = launch_vault();
    let template = ok_player();
    let queue = WorkQueue::in_vault(vault.path());
    for op in ["a", "b", "c", "d"] {
        queue.enqueue(&template, &to_work(op, op)).unwrap();
    }
    let state = serde_json::json!({
        "schema": "launch-queue-state/v1",
        "updated_at": "2026-12-17T10:00:00Z",
        "items": {
            "a": {"operation_id": "a", "project": "ok-player", "action": "to_work", "status": "running", "thread_id": "t-a"},
            "b": {"operation_id": "b", "project": "ok-player", "action": "to_work", "status": "completed_no_result", "next_step": "Decide on the codec", "result_present": false},
            "c": {"operation_id": "c", "project": "ok-player", "action": "to_work", "status": "completed", "result_present": true, "result_summary": "PR #12 merged", "result_links": ["https://example.invalid/pr/12"]},
            "e": {"operation_id": "e", "project": "ok-player", "action": "research", "status": "starting", "title": "From another device"},
            "z": {"operation_id": "z", "project": "hedroom", "status": "running"}
        }
    });
    fs::write(
        vault.path().join(QUEUE_DIR).join("state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let entries = queue.entries(&template).unwrap();
    let ids: Vec<_> = entries.iter().map(|e| e.operation_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["a", "b", "c", "d", "e"],
        "deduplicated, other projects excluded"
    );
    let sections = sections(&[], &entries, |thread| {
        if thread == "t-a" {
            Phase::WaitingForUser
        } else {
            Phase::Unknown
        }
    });
    let state_of = |op: &str| {
        sections
            .execution
            .iter()
            .chain(&sections.research)
            .find(|r| r.operation_id == op)
            .unwrap()
            .state
            .clone()
    };
    assert_eq!(state_of("a"), RowState::WaitingForUser);
    assert_eq!(
        state_of("b"),
        RowState::NoResult {
            next_step: Some("Decide on the codec".into())
        }
    );
    assert_eq!(state_of("c"), RowState::Done("PR #12 merged".into()));
    assert_eq!(state_of("d"), RowState::Queued(None));
    assert_eq!(state_of("e"), RowState::Starting);
    assert_eq!(sections.research.len(), 1);
    assert_eq!(sections.execution.len(), 4);
    assert_eq!(
        sections.execution_open(),
        3,
        "a, b and d; c collapsed under its result"
    );
    let decisions: Vec<_> = sections
        .decisions
        .iter()
        .map(|r| r.operation_id.as_str())
        .collect();
    assert_eq!(decisions, vec!["b", "a"]);
}

#[test]
fn commissions_and_questions_never_vanish() {
    let research = vec![
        Research {
            operation_id: "r1".into(),
            title: "Finished, nothing produced".into(),
            brief: "q".into(),
            scope: "s".into(),
            created_at: "2026-12-17T09:00:00Z".into(),
            thread_id: Some("t1".into()),
            brief_sent: true,
        },
        Research {
            operation_id: "r2".into(),
            title: "Asks a question".into(),
            brief: "q".into(),
            scope: "s".into(),
            created_at: "2026-12-17T10:00:00Z".into(),
            thread_id: Some("t2".into()),
            brief_sent: true,
        },
        Research {
            operation_id: "r3".into(),
            title: "Done".into(),
            brief: "q".into(),
            scope: "s".into(),
            created_at: "2026-12-17T11:00:00Z".into(),
            thread_id: Some("t3".into()),
            brief_sent: true,
        },
        Research {
            operation_id: "r4".into(),
            title: "Thread gone from the directory".into(),
            brief: "q".into(),
            scope: "s".into(),
            created_at: "2026-12-17T08:00:00Z".into(),
            thread_id: Some("t4".into()),
            brief_sent: true,
        },
    ];
    let sections = sections(&research, &[], |thread| match thread {
        "t1" => Phase::Finished { result: None },
        "t2" => Phase::WaitingForUser,
        "t3" => Phase::Finished {
            result: Some("https://example.invalid/pr/1".into()),
        },
        _ => Phase::Unknown,
    });
    assert_eq!(sections.research.len(), 4, "every commission stays listed");
    assert_eq!(sections.research_open(), 3);
    let order: Vec<_> = sections
        .research
        .iter()
        .map(|r| r.operation_id.as_str())
        .collect();
    assert_eq!(order, vec!["r3", "r2", "r1", "r4"]);
    assert_eq!(
        sections.research[0].state,
        RowState::Done("https://example.invalid/pr/1".into())
    );
    let decisions: Vec<_> = sections
        .decisions
        .iter()
        .map(|r| r.operation_id.as_str())
        .collect();
    assert_eq!(
        decisions,
        vec!["r2", "r1"],
        "open question and no-result stay on top"
    );
}

#[test]
fn short_title_takes_the_first_line() {
    assert_eq!(short_title("\n  Fix it  \nmore"), "Fix it");
    let long = "x".repeat(100);
    assert_eq!(short_title(&long).chars().count(), 81);
}

#[test]
fn mapping_entry_reads_the_slug_only() {
    let vault = tempfile::tempdir().unwrap();
    assert_eq!(mapping_entry(vault.path(), "ok-player").unwrap(), None);
    let path = vault.path().join(MAPPING_PATH);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        PILOT_MAPPING
            .replace("\n", "\n    ")
            .replacen("", "projects:\n  ok-player:\n    ", 1),
    )
    .unwrap();
    let entry = mapping_entry(vault.path(), "ok-player").unwrap().unwrap();
    assert_eq!(
        entry["manager_thread"],
        "thread:delegated-task:synthetic-manager"
    );
    assert_eq!(mapping_entry(vault.path(), "hedroom").unwrap(), None);
}

#[test]
fn grove3991_state_items_read_every_project_and_fill_keys() {
    let vault = launch_vault();
    let queue = WorkQueue::in_vault(vault.path());
    assert!(queue.state_items().unwrap().is_empty(), "no state.json yet");
    fs::create_dir_all(vault.path().join(QUEUE_DIR)).unwrap();
    let state = serde_json::json!({
        "schema": "launch-queue-state/v1",
        "items": {
            "a": {"project": "ok-player", "status": "running", "thread_id": "t-a"},
            "b": {"operation_id": "b", "project": "hedroom", "status": "completed_no_result", "next_step": "Pick a codec"}
        }
    });
    fs::write(
        vault.path().join(STATE_PATH),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let items = queue.state_items().unwrap();
    let ids: Vec<_> = items
        .iter()
        .map(|i| (i.operation_id.as_str(), i.project.as_str()))
        .collect();
    assert_eq!(ids, vec![("a", "ok-player"), ("b", "hedroom")]);
    assert_eq!(items[1].next_step.as_deref(), Some("Pick a codec"));

    let mut changes = crate::Changes::default();
    assert!(!queue_state_changed(&changes));
    changes.directories.insert("stat".into());
    assert!(!queue_state_changed(&changes), "a name prefix is no parent");
    changes.directories.insert("state/dev/launch".into());
    assert!(queue_state_changed(&changes));
    let mut changes = crate::Changes::default();
    changes.changed.insert(STATE_PATH.into());
    assert!(queue_state_changed(&changes));
    // The watcher reports the state file as a directory hint, like the rollup.
    let mut changes = crate::Changes::default();
    changes.directories.insert(STATE_PATH.into());
    assert!(queue_state_changed(&changes));
}
