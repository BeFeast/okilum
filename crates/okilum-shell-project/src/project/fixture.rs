//! Non-publishing visual fixture and native UI test gateway. No real OAuth,
//! threads or projects are touched; the production ProjectView renders it.
use super::*;
use okilum_t3::{
    Capabilities, GatewayError, ModelSelection, OutgoingMessage, Project, SendReceipt,
    ThreadConfiguration, ThreadPage, ThreadQuery, ThreadSummary,
};
use std::sync::Mutex;

/// Reader normalizes its vault root. Build all fixture paths in that same form,
/// including on macOS where the temporary directory is reached through /var.
#[cfg(any(test, feature = "test-support"))]
pub fn canonical_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

/// Join every owned worker before reporting its first panic. Cleanup must keep
/// the original test failure when it runs during unwinding, rather than aborting
/// the binary with a second panic from Drop.
#[cfg(test)]
pub(super) fn join_workers(workers: impl IntoIterator<Item = std::thread::JoinHandle<()>>) {
    let mut failure = None;
    for worker in workers {
        if let Err(error) = worker.join() {
            if failure.is_none() {
                failure = Some(error);
            }
        }
    }
    if !std::thread::panicking() {
        if let Some(error) = failure {
            std::panic::resume_unwind(error);
        }
    }
}

type Result<T> = std::result::Result<T, GatewayError>;
#[derive(Default)]
pub struct Fake {
    pub revoked: bool,
    pub many_models: bool,
    pub picker_reference: bool,
    pub model_catalog: Mutex<Option<Capabilities>>,
    pub connection_status: Option<GatewayStatus>,
    pub wrong_project: bool,
    pub fail_first: bool,
    pub sends: Mutex<Vec<OutgoingMessage>>,
    pub reads: Mutex<Vec<ThreadQuery>>,
    pub threads: Mutex<Vec<ThreadSummary>>,
    pub list_error: Mutex<Option<String>>,
    pub model_current: Mutex<Option<ModelSelection>>,
    pub model_failure: Mutex<Option<GatewayError>>,
    pub model_read_failure: Mutex<Option<GatewayError>>,
    pub question_failure: Option<GatewayError>,
    pub model_writes: Mutex<Vec<ModelSelection>>,
    pub grown: Mutex<bool>,
    pub local_projects: Mutex<Option<Vec<Project>>>,
    pub local_creates: Mutex<Vec<String>>,
    pub local_starts: Mutex<Vec<String>>,
    /// `(project, title)` of every edit-batch session (#3961); `None` keeps
    /// the gateway's own refusal to create sessions.
    pub batch_sessions: Mutex<Option<Vec<(String, String)>>>,
    /// Replays one frame of the recorded T3 launch fixture (#1420):
    /// `{"frame": {manager, executors}, "timelines": {...}, "receipt": {...}}`.
    pub launch_t3: Mutex<Option<serde_json::Value>>,
    /// Threads read while `launch_t3` is set, in order.
    pub launch_reads: Mutex<Vec<String>>,
}
impl ManagerGateway for Fake {
    fn status(&self) -> GatewayStatus {
        if let Some(status) = &self.connection_status {
            return status.clone();
        }
        if self.revoked {
            GatewayStatus::Revoked
        } else {
            GatewayStatus::Connected {
                expires_at: u64::MAX,
            }
        }
    }
    fn server_identity(&self) -> Result<ServerIdentity> {
        Ok(ServerIdentity {
            environment_id: "environment:fixture".into(),
            label: "Fixture".into(),
        })
    }
    fn list_projects(&self) -> Result<Vec<Project>> {
        if let Some(projects) = self.local_projects.lock().unwrap().clone() {
            return Ok(projects);
        }
        Ok(vec![Project {
            id: "fixture-executors".into(),
            title: "Executors".into(),
            workspace_root: "/server/repo".into(),
            default_model_selection: Some(ModelSelection {
                instance_id: "codex".into(),
                model: "gpt-6.1-sol".into(),
                options: vec![],
            }),
            ..Default::default()
        }])
    }
    fn create_project(&self, title: &str, root: &str) -> Result<Project> {
        self.local_creates.lock().unwrap().push(root.into());
        let project = Project {
            id: "fixture-local".into(),
            title: title.into(),
            workspace_root: root.into(),
            ..Default::default()
        };
        self.local_projects
            .lock()
            .unwrap()
            .as_mut()
            .expect("local fixture explicitly enabled")
            .push(project.clone());
        Ok(project)
    }
    fn read_project(&self, id: &str) -> Result<Project> {
        self.list_projects()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| GatewayError::Protocol("Project not found".into()))
    }
    fn start_manager(&self, project: &str, _: &str, _: &str) -> Result<String> {
        self.local_starts.lock().unwrap().push(project.into());
        Ok("mcp:fixture-local-manager".into())
    }
    fn manager_operation_scope(&self, _: Option<&str>) -> Result<String> {
        match *self.batch_sessions.lock().unwrap() {
            Some(_) => Ok("fixture-scope".into()),
            None => Err(GatewayError::NotConnected),
        }
    }
    fn create_empty_manager(
        &self,
        _: Option<&str>,
        project: &str,
        title: &str,
        _: &str,
        _: &str,
    ) -> Result<String> {
        match self.batch_sessions.lock().unwrap().as_mut() {
            Some(sessions) => {
                sessions.push((project.into(), title.into()));
                Ok("mcp:fixture-batch".into())
            }
            None => Err(GatewayError::Unsupported {
                tool: "t3_thread_launch".into(),
            }),
        }
    }
    fn list_threads(&self, project: &str) -> Result<Vec<ThreadSummary>> {
        if let Some(t3) = self.launch_t3.lock().unwrap().as_ref() {
            assert_eq!(project, "fixture-executors");
            return serde_json::from_value(t3["frame"]["executors"].clone())
                .map_err(|error| GatewayError::Protocol(error.to_string()));
        }
        if let Some(error) = self.list_error.lock().unwrap().clone() {
            return Err(GatewayError::Protocol(error));
        }
        Ok(self.threads.lock().unwrap().clone())
    }
    fn read_thread(&self, q: &ThreadQuery) -> Result<ThreadPage> {
        self.reads.lock().unwrap().push(q.clone());
        if self.revoked {
            return Err(GatewayError::Revoked);
        }
        if let Some(t3) = self.launch_t3.lock().unwrap().as_ref() {
            return launch_page(t3, q, &mut self.launch_reads.lock().unwrap());
        }
        let grown = *self.grown.lock().unwrap();
        let project_id = if self.local_projects.lock().unwrap().is_some() {
            "fixture-local"
        } else {
            "fixture-managers"
        };
        let items = if q.after_position.is_some() {
            serde_json::json!([])
        } else if self.picker_reference {
            serde_json::json!([
                {"position":0,"itemId":"user-0","messageId":"message-0","type":"user_message","status":"completed","text":"The model picker should stay quick and easy to use in a narrow Manager panel.","updatedAt":"now"},
                {"position":1,"itemId":"reply-1","messageId":"message-1","type":"assistant_message","status":"completed","text":"The connection is ready. Your current model is **GPT-6 Astra**, with **High** reasoning.\n\n- Search across your connected providers.\n- Star the models you use most often.\n- Choose only the reasoning options supported by that model.\n\nYour draft stays here while you compare models.","updatedAt":"now"}
            ])
        } else {
            serde_json::json!([
                {"position":0,"itemId":"user-0","messageId":"message-0","type":"user_message","status":"completed","text":"What is the next step for this project?","updatedAt":"now"},
                {"position":1,"itemId":"reply-1","messageId":"message-1","type":"assistant_message","status":if grown {"completed"}else{"running"},"text":if grown {"The first slice is ready for review.\n\n- The manager stays in T3.\n- Your notes remain the source of truth.\n\n**Next:** check the result, then continue with the executor."}else{"The first slice is ready for review."},"updatedAt":"now"}
            ])
        };
        serde_json::from_value(serde_json::json!({
            "thread":{"threadId":q.thread_id,"projectId":if self.wrong_project {"different-project"}else{project_id},"title":"Project manager","status":if self.picker_reference {"completed"} else {"running"},"activeRunId":if self.picker_reference {None::<&str>} else {Some("run-1")},"providerInstanceId":"codex","model":if self.picker_reference {"gpt-6-astra"} else {"gpt-6.1-sol"},"runtimeMode":"full-access","updatedAt":"now"},
            "items":items,"nextPosition":1,"hasMore":false
        })).map_err(|error|GatewayError::Protocol(error.to_string()))
    }
    fn send_message(&self, message: &OutgoingMessage) -> Result<SendReceipt> {
        let mut sends = self.sends.lock().unwrap();
        sends.push(message.clone());
        if self.fail_first && sends.len() == 1 {
            return Err(GatewayError::Unreachable(
                "The response was interrupted".into(),
            ));
        }
        if let Some(t3) = self.launch_t3.lock().unwrap().as_ref() {
            return serde_json::from_value(t3["receipt"].clone())
                .map_err(|error| GatewayError::Protocol(error.to_string()));
        }
        Ok(SendReceipt {
            thread_id: message.thread_id.clone(),
            message_id: "message-sent".into(),
            run_id: "run-2".into(),
            status: "queued".into(),
            delivery: "queued".into(),
        })
    }
    fn pending_requests(&self, _: &str) -> Result<Vec<String>> {
        if let Some(error) = &self.question_failure {
            return Err(error.clone());
        }
        Ok(if self.picker_reference {
            Vec::new()
        } else {
            vec!["question-1".into()]
        })
    }
    fn capabilities(&self) -> Result<Capabilities> {
        if let Some(catalog) = self.model_catalog.lock().unwrap().clone() {
            return Ok(catalog);
        }
        let mut models = vec![
            serde_json::json!({"id":"gpt-6.1-sol"}),
            serde_json::json!({"id":"gpt-6-astra"}),
        ];
        if self.many_models {
            models.extend((0..40).map(|index| serde_json::json!({"id":format!("model-{index}"), "label":format!("Catalog model {index}")})));
        }
        serde_json::from_value(serde_json::json!({"runtimeMode":"full-access","providers":[
            {"providerInstanceId":"codex","driverKind":"codex","models":models}]}))
        .map_err(|error| GatewayError::Protocol(error.to_string()))
    }
    fn thread_configuration(&self, thread: &str) -> Result<ThreadConfiguration> {
        if let Some(error) = self.model_read_failure.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(ThreadConfiguration {
            thread_id: thread.into(),
            model_selection: self
                .model_current
                .lock()
                .unwrap()
                .clone()
                .unwrap_or(ModelSelection {
                    instance_id: "codex".into(),
                    model: "gpt-6.1-sol".into(),
                    options: vec![],
                }),
            runtime_mode: "full-access".into(),
            interaction_mode: "default".into(),
        })
    }
    fn configure_model(
        &self,
        thread: &str,
        selection: &ModelSelection,
    ) -> Result<ThreadConfiguration> {
        self.model_writes.lock().unwrap().push(selection.clone());
        if let Some(error) = self.model_failure.lock().unwrap().clone() {
            return Err(error);
        }
        *self.model_current.lock().unwrap() = Some(selection.clone());
        self.thread_configuration(thread)
    }
}

/// `t3_thread_read` of the recorded launch frame: the manager's detail, or a
/// listed executor thread's recorded timeline, paged as T3 does: oldest first
/// after a cursor (`-1` = first item), newest first without one.
fn launch_page(
    t3: &serde_json::Value,
    q: &ThreadQuery,
    reads: &mut Vec<String>,
) -> Result<ThreadPage> {
    use serde_json::json;
    reads.push(q.thread_id.clone());
    let frame = &t3["frame"];
    let page = if frame["manager"]["threadId"] == q.thread_id.as_str() {
        json!({"thread": frame["manager"], "items": [], "hasMore": false})
    } else {
        let row = frame["executors"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["threadId"] == q.thread_id.as_str())
            })
            .ok_or_else(|| GatewayError::Tool {
                code: "thread_not_found".into(),
                message: q.thread_id.clone(),
            })?;
        let mut items = t3["timelines"]
            .get(&q.thread_id)
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        match (q.after_position, q.from_start) {
            (Some(after), _) => items.retain(|item| item["position"].as_u64() > Some(after)),
            (None, true) => {}
            (None, false) => items.reverse(),
        }
        items.truncate(q.limit.unwrap_or(u32::MAX) as usize);
        json!({
            "thread": {"threadId": row["threadId"], "projectId": "fixture-executors",
                "title": row["title"], "status": row["status"], "activeRunId": row["activeRunId"],
                "providerInstanceId": "codex", "model": "gpt-6.1-sol", "runtimeMode": "full-access",
                "linkedPullRequest": null, "updatedAt": row["updatedAt"]},
            "items": items, "hasMore": false
        })
    };
    serde_json::from_value(page).map_err(|error| GatewayError::Protocol(error.to_string()))
}

pub fn view(
    state: PathBuf,
    gateway: Arc<Fake>,
    window: &mut Window,
    cx: &mut Context<ProjectView>,
) -> ProjectView {
    #[cfg(test)]
    reader_features::enable_test_modules(cx);
    let mut view = ProjectView::empty(Some(state), window, cx);
    view.binding=AreaBinding::parse("t3:\n  schema_version: 1\n  environment: example\n  manager: {project_id: fixture-managers, thread_id: 'mcp:fixture-manager', workspace_mode: local}\n  executor: {project_id: fixture-executors}\n  default_models:\n    manager: {instanceId: codex, model: gpt-6.1-sol}\n    executor: {instanceId: codex, model: gpt-6.1-sol}\n").unwrap();
    view.environment = Some(Environment::new("example", "https://t3.example.test").unwrap());
    view.origin.update(cx, |input, cx| {
        input.set_value("https://t3.example.test", window, cx)
    });
    view.gateway = Some(gateway);
    view.chat = Some(Conversation::new("mcp:fixture-manager"));
    view.reason = None;
    view.start_polling(window, cx);
    view
}

/// Deterministic screenshot fixture. These are advertised per-model option
/// descriptors, not provider-family assumptions in the production picker.
#[cfg(any(test, feature = "project-ui-harness"))]
fn picker_reference_catalog() -> Capabilities {
    use serde_json::json;
    let effort = |levels: &[(&str, &str)], default: &str| {
        json!({
            "type":"select","id":"reasoningEffort","label":"Reasoning",
            "description":"Choose the reasoning level supported by this model.",
            "options":levels.iter().map(|(id,label)| json!({"id":id,"label":label,"isDefault":*id==default})).collect::<Vec<_>>(),
            "currentValue":default
        })
    };
    let fast = json!({"type":"boolean","id":"fastMode","label":"Fast","description":"Prefer faster responses when available.","currentValue":false});
    let model = |id: &str,
                 name: &str,
                 short: &str,
                 vendor: &str,
                 descriptors: Vec<serde_json::Value>| {
        json!({
            "id":id,"label":name,"shortName":short,"subProvider":vendor,"capabilities":{"optionDescriptors":descriptors}
        })
    };
    let standard_effort = effort(
        &[
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Extra High"),
            ("max", "Max"),
        ],
        "medium",
    );
    let mut claude_effort = effort(
        &[
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("max", "Max"),
            ("ultrathink", "Ultracode"),
        ],
        "high",
    );
    claude_effort["promptInjectedValues"] = json!(["ultrathink"]);
    serde_json::from_value(json!({"runtimeMode":"full-access","providers":[
        {"providerInstanceId":"codex","driverKind":"codex","displayName":"OpenAI","models":[
            model("gpt-6-astra","OpenAI · GPT-6 Astra","GPT-6 Astra","OpenAI",vec![standard_effort.clone(),fast.clone()]),
            model("gpt-6.1-sol","OpenAI · GPT-6.1 Sol","GPT-6.1 Sol","OpenAI",vec![standard_effort.clone()]),
            model("gpt-6-luna","OpenAI · GPT-6 Luna","GPT-6 Luna","OpenAI",vec![standard_effort.clone(),fast])
        ]},
        {"providerInstanceId":"claude-primary","driverKind":"claudeAgent","displayName":"Claude","models":[
            model("claude-opus-5-5","Anthropic · Claude Opus 5.5","Claude Opus 5.5","Anthropic",vec![claude_effort]),
            model("claude-fable-5-1","Anthropic · Claude Fable 5.1","Claude Fable 5.1","Anthropic",vec![effort(&[("low","Low"),("high","High")],"high")])
        ]},
        {"providerInstanceId":"claude-relay","driverKind":"claudeAgent","displayName":"Claude → Astra","models":[
            model("gpt-6-astra","OpenAI · GPT-6 Astra","GPT-6 Astra","OpenAI",vec![standard_effort])
        ]},
        {"providerInstanceId":"grok","driverKind":"grok","displayName":"Grok","models":[
            model("grok-4-7","xAI · Grok 4.7","Grok 4.7","xAI",vec![]),
            model("grok-4-7-fast","xAI · Grok 4.7 Fast","Grok 4.7 Fast","xAI",vec![])
        ]},
        {"providerInstanceId":"opencode","driverKind":"opencode","displayName":"OpenCode","models":[
            model("kimi-k3","Moonshot · Kimi K3","Kimi K3","Moonshot",vec![]),
            model("deepseek-v4","DeepSeek · DeepSeek V4","DeepSeek V4","DeepSeek",vec![])
        ]},
        {"providerInstanceId":"antigravity","driverKind":"antigravity","displayName":"Antigravity","models":[
            model("gemini-3-8-flash","Google · Gemini 3.8 Flash","Gemini 3.8 Flash","Google",vec![])
        ]}
    ]})).expect("typed reference model catalog")
}

#[cfg(feature = "project-ui-harness")]
fn picker_reference_preferences(state: &std::path::Path) {
    use sha2::{Digest as _, Sha256};
    let origin = "https://t3.example.test";
    let directory = state.join("manager-model-preferences");
    std::fs::create_dir_all(&directory).expect("isolated model preference directory");
    let path = directory.join(format!("{:x}.json", Sha256::digest(origin.as_bytes())));
    if path.exists() {
        return;
    } // Explicit fixture edits survive its restart.
    std::fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({
            "version":1,"origin":origin,"instances":{
                "codex":{"gpt-6-astra":{"favorite":true},"gpt-6.1-sol":{"favorite":true}},
                "claude-primary":{"claude-opus-5-5":{"favorite":true}},
                "grok":{"grok-4-7":{"favorite":true}}
            }
        }))
        .unwrap(),
    )
    .expect("isolated model preferences");
}

#[cfg(feature = "project-ui-harness")]
pub fn open_with_mounted_header(
    open_mounted_header: fn(PathBuf, Arc<Fake>, &mut App),
    cx: &mut App,
) -> bool {
    #[cfg(native_manager)]
    if threads::native_fixture::open(cx) {
        return true;
    }
    let Ok(mode) = std::env::var("OKILUM_PROJECT_UI_FIXTURE") else {
        return false;
    };
    if mode.ends_with("light") {
        gpui_component::Theme::change(gpui_component::ThemeMode::Light, None, cx);
    } else {
        gpui_component::Theme::change(gpui_component::ThemeMode::Dark, None, cx);
    }
    brand::apply_theme(cx);
    let picker_reference = matches!(
        mode.as_str(),
        "picker-reference-light" | "picker-reference-dark"
    );
    let mounted_header = matches!(
        mode.as_str(),
        "mounted-header-light" | "mounted-header-dark"
    );
    let performance = cfg!(target_os = "linux") && mode == "performance";
    if picker_reference || mounted_header || performance {
        reader_features::set_enabled(reader_features::Feature::Agents, true, cx);
    }
    let state = reader_history::state_directory().expect("isolated fixture state");
    if picker_reference {
        picker_reference_preferences(&state);
    }
    let gateway = Arc::new(Fake {
        revoked: mode.starts_with("revoked"),
        picker_reference,
        many_models: true,
        model_catalog: Mutex::new(picker_reference.then(picker_reference_catalog)),
        model_current: Mutex::new(picker_reference.then(|| serde_json::from_value(serde_json::json!({
            "instanceId":"codex","model":"gpt-6-astra","options":[{"id":"reasoningEffort","value":"high"}]
        })).expect("reference current model"))),
        grown: Mutex::new(true),
        ..Default::default()
    });
    if mounted_header || performance {
        #[cfg(target_os = "linux")]
        super::performance::collect(cx);
        open_mounted_header(state, gateway, cx);
        return true;
    }
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(900.), px(660.)),
                cx,
            ))),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Okilum — Project fixture");
            let view = cx.new(|cx| {
                let project = view(state, gateway, window, cx);
                if picker_reference {
                    project.compose.update(cx, |input, cx| {
                        input.set_value("Keep this draft while I compare models.", window, cx)
                    });
                }
                project
            });
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    // GPUI 0.3 opens the window asynchronously.
    cx.spawn(async move |_| opened.await.expect("Project fixture window"))
        .detach();
    true
}

/// #2748: identity, section tabs, status and actions share one 40 px header
/// row. Every visible control stays inside it, vertically centred, in order,
/// without overlap or clipping; section content starts directly below it.
/// Returns whether Open in T3 is a visible header action.
#[cfg(any(test, feature = "test-support"))]
pub fn assert_one_row_header(
    mut bounds_for: impl FnMut(&'static str) -> Option<Bounds<Pixels>>,
    width: f32,
) -> bool {
    let header = bounds_for("project-chat-header").expect("one Manager header row");
    // A mounted panel may draw a 1 px edge border beside the header.
    assert!(
        (header.size.width - px(width)).abs() <= px(1.),
        "header spans the panel at {width}px: {header:?}"
    );
    assert_eq!(header.size.height, px(40.), "one compact row at {width}px");
    let mut present = Vec::new();
    let mut previous = header.left();
    for selector in [
        "project-manager-title",
        "project-section-picker",
        "project-section-label-Chat",
        "project-section-label-Rules",
        "project-section-label-Skills",
        "project-chat-status-dot",
        "project-chat-status",
        "project-connection-menu",
        "project-open-t3",
    ] {
        let Some(bounds) = bounds_for(selector) else {
            continue;
        };
        assert!(
            bounds.top() >= header.top() && bounds.bottom() <= header.bottom(),
            "{selector} shares the header row at {width}px: {bounds:?} in {header:?}"
        );
        assert!(
            (bounds.center().y - header.center().y).abs() <= px(1.),
            "{selector} is vertically centred at {width}px: {bounds:?} in {header:?}"
        );
        assert!(
            bounds.left() >= previous && bounds.right() <= header.right(),
            "{selector} keeps its order without overlap or clipping at {width}px: {bounds:?} in {header:?}"
        );
        previous = bounds.right();
        present.push((selector, bounds));
    }
    let shown = |selector: &str| present.iter().any(|(name, _)| *name == selector);
    let tabs = [
        "project-section-label-Chat",
        "project-section-label-Rules",
        "project-section-label-Skills",
    ];
    if shown("project-section-picker") {
        assert!(
            tabs.iter().all(|tab| !shown(tab)),
            "the section menu replaces the tabs at {width}px"
        );
    } else {
        for tab in tabs {
            assert!(shown(tab), "{tab} is visible at {width}px");
        }
    }
    assert!(
        shown("project-connection-menu"),
        "the Manager menu is visible at {width}px"
    );
    assert!(
        shown("project-chat-status") != shown("project-chat-status-dot"),
        "connection status is shown exactly once, as a label or its dot, at {width}px"
    );
    if width >= 560. {
        for selector in [
            "project-manager-title",
            "project-section-label-Chat",
            "project-chat-status",
            "project-open-t3",
        ] {
            assert!(shown(selector), "{selector} fits the row at {width}px");
        }
    }
    let (_, first) = present.first().unwrap();
    let (_, last) = present.last().unwrap();
    assert!(
        (first.left() - header.left() - px(design::INSET)).abs() <= px(1.),
        "row starts at the inset at {width}px: {first:?}"
    );
    assert!(
        (header.right() - last.right() - px(design::INSET)).abs() <= px(1.),
        "row ends at the inset at {width}px: {last:?}"
    );
    let content = bounds_for("project-panel-content").expect("section content");
    assert_eq!(
        content.top(),
        header.bottom(),
        "section content starts directly below the single header row at {width}px"
    );
    shown("project-open-t3")
}

#[cfg(test)]
mod picker_reference_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn reference_catalog_has_distinct_accounts_supported_options_and_a_prompt_only_claude_value() {
        let catalog = picker_reference_catalog();
        assert_eq!(catalog.providers.len(), 6);
        let snapshot = okilum_t3::models::Snapshot {
            target: okilum_t3::models::Target {
                thread_id: "qa".into(),
                project_id: "qa".into(),
            },
            catalog,
            configuration: ThreadConfiguration {
                thread_id: "qa".into(),
                model_selection: ModelSelection {
                    instance_id: "codex".into(),
                    model: "gpt-6-astra".into(),
                    options: vec![],
                },
                runtime_mode: "full-access".into(),
                interaction_mode: "default".into(),
            },
        };
        let current = &snapshot.configuration.model_selection;
        let controls = snapshot.option_controls(current);
        assert_eq!(controls[0].label, "Reasoning");
        assert!(controls[0]
            .choices
            .iter()
            .any(|choice| choice.is_default && choice.label == "Medium"));
        assert!(controls[0]
            .choices
            .iter()
            .all(|choice| !choice.prompt_injected));
        assert_eq!(controls[1].label, "Fast");
        let claude = ModelSelection {
            instance_id: "claude-primary".into(),
            model: "claude-opus-5-5".into(),
            options: vec![],
        };
        assert!(snapshot.option_controls(&claude)[0]
            .choices
            .iter()
            .any(|choice| choice.prompt_injected && choice.label == "Ultracode"));
        assert_eq!(
            snapshot.model_info(current).unwrap().display_name(),
            "GPT-6 Astra"
        );
        assert_ne!(
            snapshot.catalog.providers[1].provider_instance_id,
            snapshot.catalog.providers[2].provider_instance_id
        );
    }
}
