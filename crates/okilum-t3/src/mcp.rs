//! [`ManagerGateway`] over T3's MCP endpoint: MCP Streamable HTTP, JSON-RPC
//! 2.0, protocol 2025-06-18, with the OAuth bearer token from [`crate::oauth`].

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::environment::Environment;
use crate::gateway::{GatewayError, GatewayResult, GatewayStatus, ManagerGateway};
use crate::token::{StoredToken, TokenFreshness};
use crate::types::{
    Capabilities, ModelSelection, OutgoingMessage, Project, SendReceipt, ThreadConfiguration,
    ThreadPage, ThreadQuery, ThreadSummary,
};
use crate::unix_now;

const PROTOCOL_VERSION: &str = "2025-06-18";
const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
const PAGE_SIZE: u64 = 100;
/// A paginated listing stops here even if the server keeps offering pages.
const MAX_PAGES: usize = 50;

pub struct McpGateway {
    env: Environment,
    http: Client,
    access: crate::NetworkAccess,
    token: Mutex<Option<StoredToken>>,
    /// `None` until `initialize` succeeded; then the session id, if T3 issued one.
    session: Mutex<Option<Session>>,
    /// The last failure that says something about the connection, and the
    /// token it was seen with. A new token clears it.
    observed: Mutex<Option<(String, GatewayStatus)>>,
    next_id: AtomicU64,
}

// Discovery is bound to the initialized session and credential. A new pairing
// or a dropped session gets a fresh catalog; polling reuses it.
#[derive(Clone)]
struct Session {
    id: Option<String>,
    tools: BTreeSet<String>,
}
const REQUIRED_TOOLS: &[&str] = &["t3_environment_read", "t3_thread_read", "t3_thread_send"];
impl Session {
    fn check_required(&self) -> GatewayResult<()> {
        for &tool in REQUIRED_TOOLS {
            if !self.tools.contains(tool) {
                return Err(GatewayError::Compatibility { tool: tool.into() });
            }
        }
        Ok(())
    }
}

/// Why one HTTP round trip failed.
enum Failure {
    /// T3 no longer knows the MCP session (404 with a session id): start a new one.
    SessionGone,
    Gateway(GatewayError),
}

impl From<GatewayError> for Failure {
    fn from(error: GatewayError) -> Self {
        Failure::Gateway(error)
    }
}

impl McpGateway {
    pub fn new(env: Environment, token: Option<StoredToken>) -> anyhow::Result<Self> {
        let http = crate::network::builder(&env.origin(), Duration::from_secs(30))?
            .connect_timeout(Duration::from_secs(10))
            // A bearer token must not follow a redirect to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            env,
            http,
            access: crate::NetworkAccess::current(),
            token: Mutex::new(token),
            session: Mutex::new(None),
            observed: Mutex::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    pub fn with_access(mut self, access: crate::NetworkAccess) -> Self {
        self.access = access;
        self
    }

    pub fn environment(&self) -> &Environment {
        &self.env
    }

    /// Replaces the token after (re)connecting, or forgets it with `None`.
    pub fn set_token(&self, token: Option<StoredToken>) {
        *self.token.lock().unwrap() = token;
        *self.session.lock().unwrap() = None;
        *self.observed.lock().unwrap() = None;
    }

    /// Verify the saved credential with initialize + tools/list, without
    /// invoking a feature or starting browser authorization.
    pub fn connect(&self) -> GatewayResult<()> {
        if !self.access.allowed() {
            return Err(GatewayError::NotConnected);
        }
        let token = self.current_token()?;
        let result = self
            .ensure_session(&token)
            .and_then(|session| session.check_required());
        self.observe(&token, &result);
        result
    }

    fn observe(&self, token: &StoredToken, result: &GatewayResult<impl Sized>) {
        let observed = match result {
            Err(GatewayError::Revoked | GatewayError::InvalidCredential) => {
                Some(GatewayStatus::Revoked)
            }
            Err(GatewayError::Unreachable(detail)) => Some(GatewayStatus::Unreachable {
                detail: detail.clone(),
            }),
            _ => None,
        };
        *self.observed.lock().unwrap() =
            observed.map(|status| (token.access_token.clone(), status));
    }

    fn current_token(&self) -> GatewayResult<StoredToken> {
        let token = self
            .token
            .lock()
            .unwrap()
            .clone()
            .ok_or(GatewayError::NotConnected)?;
        if token.freshness(unix_now()) == TokenFreshness::Expired {
            return Err(GatewayError::Expired);
        }
        Ok(token)
    }

    fn call<T: DeserializeOwned>(&self, tool: &str, arguments: Value) -> GatewayResult<T> {
        let value = self.call_value(tool, arguments)?;
        serde_json::from_value(value)
            .map_err(|error| GatewayError::Protocol(format!("{tool} result: {error}")))
    }

    fn call_value(&self, tool: &str, arguments: Value) -> GatewayResult<Value> {
        let token = self.current_token()?;
        self.call_with_token(&token, tool, arguments)
    }

    fn call_with_token(
        &self,
        token: &StoredToken,
        tool: &str,
        arguments: Value,
    ) -> GatewayResult<Value> {
        let params = json!({ "name": tool, "arguments": arguments });
        let result = self.with_session(token, |session| {
            session.check_required()?;
            if !session.tools.contains(tool) {
                return Err(GatewayError::Unsupported { tool: tool.into() }.into());
            }
            self.request(token, session.id.as_deref(), "tools/call", params.clone())
        });
        self.observe(token, &result);
        tool_result(result?)
    }

    fn operation_scope(
        &self,
        token: &StoredToken,
        environment: Option<&str>,
    ) -> GatewayResult<String> {
        let mut hash = Sha256::new();
        hash.update(token.access_token.as_bytes());
        if let Some(environment) = environment {
            let result = self.call_with_token(token, "t3_environment_links", json!({}))?;
            let link = result["links"]
                .as_array()
                .and_then(|links| {
                    links
                        .iter()
                        .find(|link| link["environmentId"] == environment)
                })
                .ok_or_else(|| {
                    GatewayError::Protocol("This T3 environment is no longer linked.".into())
                })?;
            let expires = link["expiresAt"]
                .as_str()
                .filter(|stamp| !stamp.is_empty())
                .ok_or_else(|| {
                    GatewayError::Protocol("T3 did not identify the active link.".into())
                })?;
            match link["status"].as_str() {
                Some("reachable") => {}
                Some("unreachable") => {
                    return Err(GatewayError::Unreachable(
                        "Linked environment unreachable".into(),
                    ))
                }
                _ => return Err(GatewayError::Protocol("The T3 link has expired.".into())),
            }
            hash.update(b"\0");
            hash.update(environment.as_bytes());
            hash.update(b"\0");
            hash.update(expires.as_bytes());
        }
        Ok(format!("{:x}", hash.finalize()))
    }

    fn checked_operation_token(
        &self,
        scope: &str,
        environment: Option<&str>,
    ) -> GatewayResult<StoredToken> {
        let token = self.current_token()?;
        if self.operation_scope(&token, environment)? != scope {
            return Err(GatewayError::Protocol(
                "T3 sign-in or link changed. Check the earlier operation in T3 before retrying."
                    .into(),
            ));
        }
        Ok(token)
    }

    fn check_manager_target(
        &self,
        token: &StoredToken,
        environment: Option<&str>,
        project: &str,
        id: &str,
    ) -> GatewayResult<()> {
        self.manager_history(token, environment, project, id, 1)
            .map(|_| ())
    }

    fn manager_history(
        &self,
        token: &StoredToken,
        environment: Option<&str>,
        project: &str,
        id: &str,
        limit: u32,
    ) -> GatewayResult<Value> {
        let mut args =
            json!({"threadId": id, "limit": limit, "view": "messages", "maxCharsPerItem": 16000});
        if let Some(environment) = environment {
            args["environmentId"] = json!(environment);
        }
        let result = self.call_with_token(token, "t3_thread_read", args)?;
        let thread = &result["thread"];
        if thread["threadId"] != id
            || thread["projectId"] != project
            || !thread["archivedAt"].is_null()
            || !thread["deletedAt"].is_null()
        {
            return Err(GatewayError::Protocol(
                "The manager thread is no longer available in this project.".into(),
            ));
        }
        Ok(result)
    }

    /// Runs `exchange` in an initialised session, starting a new session
    /// once if T3 has dropped the old one.
    fn with_session(
        &self,
        token: &StoredToken,
        exchange: impl Fn(&Session) -> Result<Value, Failure>,
    ) -> GatewayResult<Value> {
        for _ in 0..2 {
            let session = self.ensure_session(token)?;
            match exchange(&session) {
                Ok(value) => return Ok(value),
                Err(Failure::Gateway(error)) => return Err(error),
                Err(Failure::SessionGone) => *self.session.lock().unwrap() = None,
            }
        }
        Err(GatewayError::Protocol(
            "T3 dropped the MCP session twice in a row".into(),
        ))
    }

    fn ensure_session(&self, token: &StoredToken) -> GatewayResult<Session> {
        let mut session = self.session.lock().unwrap();
        if let Some(id) = session.as_ref() {
            return Ok(id.clone());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "okilum", "version": env!("CARGO_PKG_VERSION") },
            },
        });
        let (reply, session_id) = self
            .post(token, None, false, &body)
            .map_err(gateway_error)?;
        rpc_result(reply, id, "initialize")?;
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        self.post(token, session_id.as_deref(), true, &note)
            .map_err(gateway_error)?;
        let tools = self.discover_tools(token, session_id.as_deref())?;
        let connected = Session {
            id: session_id,
            tools,
        };
        *session = Some(connected.clone());
        Ok(connected)
    }

    fn discover_tools(
        &self,
        token: &StoredToken,
        session: Option<&str>,
    ) -> GatewayResult<BTreeSet<String>> {
        #[derive(Deserialize)]
        struct Tool {
            name: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Tools {
            tools: Vec<Tool>,
            next_cursor: Option<String>,
        }
        let mut names = BTreeSet::new();
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let reply = self
                .request(token, session, "tools/list", params)
                .map_err(gateway_error)?;
            let page: Tools = serde_json::from_value(reply)
                .map_err(|e| GatewayError::Protocol(format!("tools/list: {e}")))?;
            names.extend(page.tools.into_iter().map(|tool| tool.name));
            match page.next_cursor {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(GatewayError::Protocol(
                            "tools/list cursor did not advance".into(),
                        ));
                    }
                    cursor = Some(next);
                }
                None => return Ok(names),
            }
        }
        Err(GatewayError::Protocol(
            "tools/list exceeds the discovery page limit".into(),
        ))
    }

    fn request(
        &self,
        token: &StoredToken,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let (reply, _) = self.post(token, session, true, &body)?;
        Ok(rpc_result(reply, id, method)?)
    }

    /// One POST to `/mcp`. Returns the JSON-RPC message answering `body`
    /// (none for a notification) and the session id T3 sent back.
    fn post(
        &self,
        token: &StoredToken,
        session: Option<&str>,
        initialized: bool,
        body: &Value,
    ) -> Result<(Option<Value>, Option<String>), Failure> {
        if !self.access.allowed() {
            return Err(GatewayError::NotConnected.into());
        }
        let mut request = self
            .http
            .post(self.env.mcp_url())
            .bearer_auth(&token.access_token)
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        if initialized {
            request = request.header(PROTOCOL_HEADER, PROTOCOL_VERSION);
        }
        if let Some(session) = session {
            request = request.header(SESSION_HEADER, session);
        }
        let response = request.send().map_err(|error| {
            GatewayError::Unreachable(format!("{:#}", anyhow::Error::new(error.without_url())))
        })?;
        let status = response.status();
        let session_id = response
            .headers()
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .or_else(|| session.map(str::to_owned));
        let event_stream = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        match status {
            StatusCode::UNAUTHORIZED => {
                let rejected_challenge = response
                    .headers()
                    .get_all(WWW_AUTHENTICATE)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .any(invalid_credential_challenge);
                let body = response.text().unwrap_or_default();
                let rejected = serde_json::from_str::<Value>(&body)
                    .ok()
                    .is_some_and(|body| {
                        ["error", "code"].iter().any(|key| {
                            body.get(key).and_then(Value::as_str) == Some("invalid_mcp_credential")
                        })
                    })
                    || rejected_challenge;
                return Err(if rejected {
                    GatewayError::InvalidCredential
                } else {
                    GatewayError::Revoked
                }
                .into());
            }
            StatusCode::NOT_FOUND if session.is_some() => return Err(Failure::SessionGone),
            StatusCode::FORBIDDEN => {
                return Err(GatewayError::Tool {
                    code: "forbidden".into(),
                    message: snippet(&response.text().unwrap_or_default()),
                }
                .into())
            }
            status if !status.is_success() => {
                return Err(GatewayError::Protocol(format!("HTTP {status}")).into())
            }
            _ => {}
        }
        let Some(id) = body.get("id") else {
            return Ok((None, session_id));
        };
        let reply = if event_stream {
            reply_from_events(BufReader::new(response), id)?
        } else {
            let text = response.text().map_err(|error| {
                GatewayError::Unreachable(format!("{:#}", anyhow::Error::new(error.without_url())))
            })?;
            serde_json::from_str(&text).ok()
        };
        let reply = reply.ok_or_else(|| {
            GatewayError::Protocol("response ended without a matching JSON-RPC reply".into())
        })?;
        Ok((Some(reply), session_id))
    }

    fn paginate<T: DeserializeOwned>(
        &self,
        tool: &str,
        arguments: Value,
        field: &str,
    ) -> GatewayResult<Vec<T>> {
        self.paginate_with_limit(tool, arguments, field, MAX_PAGES)
    }

    fn paginate_with_limit<T: DeserializeOwned>(
        &self,
        tool: &str,
        arguments: Value,
        field: &str,
        max_pages: usize,
    ) -> GatewayResult<Vec<T>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            next_cursor: Option<u64>,
            #[serde(flatten)]
            rest: serde_json::Map<String, Value>,
        }
        let mut all = Vec::new();
        let mut cursor = 0;
        for _ in 0..max_pages {
            let mut args = arguments.clone();
            args["cursor"] = cursor.into();
            args["limit"] = PAGE_SIZE.into();
            let page: Page = self.call(tool, args)?;
            let items = page
                .rest
                .get(field)
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            let items: Vec<T> = serde_json::from_value(items)
                .map_err(|error| GatewayError::Protocol(format!("{tool} {field}: {error}")))?;
            all.extend(items);
            match page.next_cursor {
                Some(next) if next > cursor => cursor = next,
                None => return Ok(all),
                Some(_) => {
                    return Err(GatewayError::Protocol(format!(
                        "{tool}: pagination cursor did not advance"
                    )))
                }
            }
        }
        Err(GatewayError::Protocol(format!(
            "{tool}: listing exceeds {max_pages} pages"
        )))
    }

    fn hydrate_pending_waits(
        &self,
        rows: &mut [ThreadSummary],
        project_id: Option<&str>,
        environment_id: Option<&str>,
    ) {
        #[derive(Deserialize)]
        struct Read {
            thread: WaitState,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WaitState {
            thread_id: String,
            project_id: String,
            status: String,
            pending_request_count: u64,
        }

        for row in rows {
            if row.activity_run_status.as_deref().unwrap_or(&row.status) != "waiting"
                || row.settled
                || row.settled_at.is_some()
                || row.pending_request_count.is_some()
                || row.has_pending_user_input
                || row.has_pending_approvals
                || !self.access.allowed()
            {
                continue;
            }
            let Some(project_id) = project_id.or(row.project_id.as_deref()) else {
                continue;
            };
            // Read metadata beyond the end of the timeline. Returning a child's
            // final message can mark its result delivered in T3.
            const MAX_SAFE_POSITION: u64 = (1 << 53) - 1;
            let mut args = json!({
                "threadId": row.thread_id,
                "afterPosition": MAX_SAFE_POSITION,
                "limit": 1,
                "maxCharsPerItem": 1,
                "runLimit": 1,
            });
            if let Some(environment_id) = environment_id {
                args["environmentId"] = environment_id.into();
            }
            let Ok(Read { thread }) = self.call("t3_thread_read", args) else {
                continue;
            };
            if thread.thread_id == row.thread_id
                && thread.project_id == project_id
                && thread.status == "waiting"
            {
                row.pending_request_count = Some(thread.pending_request_count);
            }
        }
    }
}

impl ManagerGateway for McpGateway {
    fn start_manager(&self, project_id: &str, title: &str, message: &str) -> GatewayResult<String> {
        let result = self.call_value(
            "t3_thread_launch",
            json!({
                "projectId": project_id, "title": title, "message": message,
                "workspaceStrategy": {"type": "root"}
            }),
        )?;
        if result.get("projectId").and_then(Value::as_str) != Some(project_id) {
            return Err(GatewayError::Protocol(
                "Created manager project is unconfirmed; do not start another".into(),
            ));
        }
        result
            .get("threadId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                GatewayError::Protocol(
                    "Manager launch receipt has no thread id; do not retry".into(),
                )
            })
    }

    fn server_identity(&self) -> GatewayResult<crate::ServerIdentity> {
        self.call("t3_environment_read", json!({}))
    }

    fn token_expires_at(&self) -> Option<u64> {
        self.token
            .lock()
            .unwrap()
            .as_ref()
            .map(|token| token.expires_at)
    }

    fn status(&self) -> GatewayStatus {
        let Some(token) = self.token.lock().unwrap().clone() else {
            return GatewayStatus::NotConnected;
        };
        if token.freshness(unix_now()) == TokenFreshness::Expired {
            return GatewayStatus::Expired;
        }
        if let Some((seen_with, status)) = self.observed.lock().unwrap().as_ref() {
            if *seen_with == token.access_token {
                return status.clone();
            }
        }
        match token.freshness(unix_now()) {
            TokenFreshness::Valid => GatewayStatus::Connected {
                expires_at: token.expires_at,
            },
            TokenFreshness::ExpiresSoon => GatewayStatus::ExpiresSoon {
                expires_at: token.expires_at,
            },
            TokenFreshness::Expired => GatewayStatus::Expired,
        }
    }

    fn list_projects(&self) -> GatewayResult<Vec<Project>> {
        self.paginate("t3_project_list", json!({}), "projects")
    }

    fn linked_environments(&self) -> GatewayResult<Vec<crate::LinkedEnvironment>> {
        #[derive(Deserialize)]
        struct Listed {
            links: Vec<crate::LinkedEnvironment>,
        }
        // A server can gain the optional tool after an upgrade. Re-discover
        // capabilities on the picker's next retry if the cached list lacks it.
        let result = self.call("t3_environment_links", json!({}));
        if matches!(
            result,
            Err(GatewayError::Unsupported { .. } | GatewayError::Compatibility { .. })
        ) {
            *self.session.lock().unwrap() = None;
        }
        let listed: Listed = result?;
        Ok(listed.links)
    }

    fn linked_projects(&self, environment_id: &str) -> GatewayResult<Vec<Project>> {
        self.paginate(
            "t3_project_list",
            json!({ "environmentId": environment_id }),
            "projects",
        )
    }

    fn linked_threads(&self, environment_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        // This is one logical listing for the entire machine, so its cap
        // must accommodate more threads than a per-project listing.
        let mut rows: Vec<ThreadSummary> = self.paginate_with_limit(
            "t3_thread_list",
            json!({ "environmentId": environment_id, "allProjects": true, "includeSubagents": true }),
            "threads",
            200,
        )?;
        if rows
            .iter()
            .any(|row| row.project_id.as_deref().is_none_or(str::is_empty))
        {
            return Err(GatewayError::Protocol(
                "t3_thread_list: a linked thread has no projectId".into(),
            ));
        }
        self.hydrate_pending_waits(&mut rows, None, Some(environment_id));
        Ok(rows)
    }

    fn read_project(&self, project_id: &str) -> GatewayResult<Project> {
        self.call("t3_project_read", json!({ "projectId": project_id }))
    }

    fn set_project_icon(
        &self,
        project_id: &str,
        icon: Option<&crate::projects::icon::ProjectIcon>,
    ) -> GatewayResult<Project> {
        // `null` clears the override; omitted fields stay as they are.
        // The advertised input schema shows `projectIcon` as an object only:
        // T3 drops the `null` branch of every optional property when it
        // advertises a tool, but decodes the call with its own
        // `optional(NullOr(ProjectIconOverride))` payload, so `null` is the
        // supported reset (#1765).
        let args = json!({ "projectId": project_id, "projectIcon": icon });
        self.call_value("t3_project_update", args)?;
        let project = self.read_project(project_id)?;
        if project.project_icon.as_ref() != icon {
            return Err(GatewayError::Protocol(
                "T3 did not keep the project icon".into(),
            ));
        }
        Ok(project)
    }

    /// `t3_project_create`; the project is read back from T3's list by
    /// its workspace root, so the tool's own result shape does not matter.
    fn create_project(&self, title: &str, workspace_root: &str) -> GatewayResult<Project> {
        let args = json!({ "title": title, "workspaceRoot": workspace_root });
        self.call_value("t3_project_create", args)?;
        let root = workspace_root.trim_end_matches('/');
        self.list_projects()?
            .into_iter()
            .find(|project| project.workspace_root.trim_end_matches('/') == root)
            .ok_or_else(|| {
                GatewayError::Protocol(format!("T3 does not list a project at {workspace_root}"))
            })
    }

    fn picker_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        let mut rows = self.list_threads(project_id)?;
        self.hydrate_pending_waits(&mut rows, Some(project_id), None);
        Ok(rows)
    }

    fn list_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        let args = json!({ "projectId": project_id, "includeSubagents": true });
        self.paginate("t3_thread_list", args, "threads")
    }

    fn read_thread(&self, query: &ThreadQuery) -> GatewayResult<ThreadPage> {
        self.call("t3_thread_read", query.arguments())
    }

    fn send_message(&self, message: &OutgoingMessage) -> GatewayResult<SendReceipt> {
        self.call("t3_thread_send", message.arguments())
    }

    fn manager_operation_scope(&self, environment: Option<&str>) -> GatewayResult<String> {
        if !self.access.allowed() {
            return Err(GatewayError::NotConnected);
        }
        self.operation_scope(&self.current_token()?, environment)
    }

    fn prepare_linked_message(
        &self,
        environment_id: &str,
        project_id: &str,
        thread_id: &str,
        retained_scope: Option<&str>,
    ) -> GatewayResult<crate::LinkedMessageRoute<'_>> {
        let token = self.current_token()?;
        let scope = self.operation_scope(&token, Some(environment_id))?;
        if retained_scope.is_some_and(|retained| retained != scope) {
            return Err(GatewayError::Protocol(
                "T3 sign-in or link changed. Check delivery or discard the pending send.".into(),
            ));
        }
        let history =
            self.manager_history(&token, Some(environment_id), project_id, thread_id, 1)?;
        let after_position = history["items"]
            .as_array()
            .ok_or_else(|| {
                GatewayError::Protocol("T3 did not return the manager timeline.".into())
            })?
            .iter()
            .map(|item| {
                item["position"]
                    .as_i64()
                    .filter(|position| *position >= 0)
                    .ok_or_else(|| {
                        GatewayError::Protocol("Invalid manager timeline position.".into())
                    })
            })
            .try_fold(-1, |latest, position| {
                Ok::<_, GatewayError>(latest.max(position?))
            })?;
        let environment = environment_id.to_owned();
        let thread = thread_id.to_owned();
        let dispatch = Box::new(move |message: &OutgoingMessage| {
            if message.thread_id != thread {
                return Err(GatewayError::Protocol(
                    "Linked message target changed.".into(),
                ));
            }
            let mut arguments = message.arguments();
            arguments["environmentId"] = json!(environment);
            linked_message_receipt(
                &thread,
                self.call_with_token(&token, "t3_thread_send", arguments)?,
            )
        });
        Ok(crate::LinkedMessageRoute {
            scope,
            after_position,
            dispatch,
        })
    }

    fn linked_message_visible(
        &self,
        environment_id: &str,
        project_id: &str,
        record: &crate::chat::MessageRecord,
    ) -> GatewayResult<bool> {
        let history = self.manager_history(
            &self.current_token()?,
            Some(environment_id),
            project_id,
            &record.message.thread_id,
            100,
        )?;
        Ok(linked_message_candidate(&history, record))
    }

    fn verify_manager_target(
        &self,
        environment: Option<&str>,
        project: &str,
        thread: &str,
    ) -> GatewayResult<()> {
        self.check_manager_target(&self.current_token()?, environment, project, thread)
    }

    fn create_empty_manager(
        &self,
        environment: Option<&str>,
        project: &str,
        title: &str,
        request: &str,
        scope: &str,
    ) -> GatewayResult<String> {
        let token = self.checked_operation_token(scope, environment)?;
        let mut args = json!({"projectId": project, "title": title, "clientRequestId": request});
        if let Some(environment) = environment {
            args["environmentId"] = json!(environment);
        }
        let result = self.call_with_token(&token, "t3_thread_launch", args)?;
        let id = result["threadId"]
            .as_str()
            .filter(|id| !id.trim().is_empty());
        let Some(id) = id.filter(|_| {
            result["projectId"] == project && result.get("runId").is_some_and(Value::is_null)
        }) else {
            return Err(GatewayError::Protocol(
                "T3 did not confirm an empty thread in this project.".into(),
            ));
        };
        self.check_manager_target(&token, environment, project, id)?;
        Ok(id.to_owned())
    }

    fn pending_requests(&self, thread_id: &str) -> GatewayResult<Vec<String>> {
        let pending = self.call_value(
            "t3_pending_request",
            json!({ "action": "list", "threadId": thread_id }),
        )?;
        // The consolidated tool promises ids, not a count or question bodies.
        // Keep the previous requestIds response and tolerate the equivalent
        // bare-array/ids projections. Unknown shapes remain visibly unavailable.
        // An answer that calls itself incomplete cannot withdraw a question.
        let more = ["hasMore", "hasMoreHistory", "truncated", "partial"]
            .iter()
            .any(|key| pending.get(key).and_then(Value::as_bool) == Some(true))
            || ["nextCursor", "historyCursor"]
                .iter()
                .any(|key| pending.get(key).is_some_and(|cursor| !cursor.is_null()));
        if more {
            return Err(GatewayError::Protocol(
                "T3 listed only part of the pending questions".into(),
            ));
        }
        let ids = pending
            .get("requestIds")
            .or_else(|| pending.get("ids"))
            .unwrap_or(&pending);
        serde_json::from_value(ids.clone())
            .map_err(|error| GatewayError::Protocol(format!("t3_pending_request ids: {error}")))
    }

    fn pending_request_questions(
        &self,
        thread_id: &str,
        request_id: &str,
    ) -> GatewayResult<Vec<crate::PendingQuestion>> {
        let request = self.call_value(
            "t3_pending_request",
            json!({ "action": "read", "threadId": thread_id, "requestId": request_id }),
        )?;
        // A reply about another request is not this question's text.
        if let Some(echoed) = request.get("requestId").and_then(Value::as_str) {
            if echoed != request_id {
                return Err(GatewayError::Protocol(format!(
                    "t3_pending_request read returned {echoed}, not {request_id}"
                )));
            }
        }
        let questions = request.get("questions").cloned().ok_or_else(|| {
            GatewayError::Protocol("t3_pending_request read has no questions".into())
        })?;
        serde_json::from_value(questions).map_err(|error| {
            GatewayError::Protocol(format!("t3_pending_request questions: {error}"))
        })
    }

    fn respond_pending_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &Value,
    ) -> GatewayResult<()> {
        if !crate::NetworkAccess::current().allowed() {
            return Err(GatewayError::NotConnected);
        }
        if thread_id.trim().is_empty()
            || request_id.trim().is_empty()
            || !answers.as_object().is_some_and(|answers| {
                !answers.is_empty() && answers.keys().all(|key| !key.trim().is_empty())
            })
        {
            return Err(GatewayError::Protocol(
                "A pending question response requires a thread, request and keyed answers".into(),
            ));
        }
        let receipt = self.call_value(
            "t3_pending_request",
            json!({
                "action": "respond",
                "threadId": thread_id,
                "requestId": request_id,
                "answers": answers,
            }),
        )?;
        if receipt.get("sequence").and_then(Value::as_u64).is_none() {
            return Err(GatewayError::Protocol(
                "T3 did not confirm the pending question response".into(),
            ));
        }
        Ok(())
    }

    fn capabilities(&self) -> GatewayResult<Capabilities> {
        self.call("orchestrator_capabilities", json!({}))
    }

    fn thread_configuration(&self, thread_id: &str) -> GatewayResult<ThreadConfiguration> {
        self.call("t3_thread_configure", json!({ "threadId": thread_id }))
    }

    fn configure_model(
        &self,
        thread_id: &str,
        selection: &ModelSelection,
    ) -> GatewayResult<ThreadConfiguration> {
        let args = json!({ "threadId": thread_id, "modelSelection": selection });
        self.call_value("t3_thread_configure", args)?;
        self.thread_configuration(thread_id)
    }
}

// Challenge parameters belong to their authentication scheme. Commas inside
// quoted values are data, so a realm cannot manufacture an error parameter.
fn invalid_credential_challenge(header: &str) -> bool {
    let mut parts = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (index, ch) in header.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == ',' && !quoted {
            parts.push(header[start..index].trim());
            start = index + 1;
        }
    }
    if quoted || escaped {
        return false;
    }
    parts.push(header[start..].trim());
    let mut bearer = false;
    for part in parts {
        let boundary = part
            .find(|ch: char| ch.is_ascii_whitespace() || ch == '=')
            .unwrap_or(part.len());
        let (name, tail) = part.split_at(boundary);
        let tail = tail.trim_start();
        let parameter = if tail.starts_with('=') {
            part
        } else {
            bearer = name.eq_ignore_ascii_case("Bearer");
            tail
        };
        if bearer {
            if let Some((name, value)) = parameter.split_once('=') {
                let value = value.trim();
                let value = value
                    .strip_prefix('"')
                    .and_then(|value| value.strip_suffix('"'))
                    .unwrap_or(value);
                if name.trim().eq_ignore_ascii_case("error") && value == "invalid_mcp_credential" {
                    return true;
                }
            }
        }
    }
    false
}

fn gateway_error(failure: Failure) -> GatewayError {
    match failure {
        Failure::Gateway(error) => error,
        Failure::SessionGone => GatewayError::Protocol("T3 dropped the MCP session".into()),
    }
}

/// The `result` of a JSON-RPC reply, or its `error` as a protocol failure.
fn rpc_result(reply: Option<Value>, id: u64, method: &str) -> GatewayResult<Value> {
    let reply = reply.ok_or_else(|| GatewayError::Protocol(format!("{method}: empty reply")))?;
    if reply.get("id") != Some(&Value::from(id)) {
        return Err(GatewayError::Protocol(format!(
            "{method}: reply for another request"
        )));
    }
    if let Some(error) = reply.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("no message");
        return Err(GatewayError::Protocol(format!("{method}: {message}")));
    }
    reply
        .get("result")
        .cloned()
        .ok_or_else(|| GatewayError::Protocol(format!("{method}: reply without a result")))
}

fn linked_message_receipt(thread: &str, value: Value) -> GatewayResult<SendReceipt> {
    let invalid = || GatewayError::Protocol("Invalid linked message receipt.".into());
    let receipt: SendReceipt = serde_json::from_value(value).map_err(|_| invalid())?;
    if receipt.thread_id != thread
        || receipt.message_id.trim().is_empty()
        || receipt.run_id.trim().is_empty()
        || !matches!(receipt.delivery.as_str(), "started" | "queued")
    {
        return Err(invalid());
    }
    Ok(receipt)
}

// An MCP receipt can be lost before Okilum learns the server's message ID.
// Matching text after our last read is evidence for the user's confirmation,
// never authority to clear a pending operation automatically. Older retained
// records without a server timeline position cannot establish a match safely
// across local and remote clocks, so the check stays conservative.
fn linked_message_candidate(history: &Value, record: &crate::chat::MessageRecord) -> bool {
    let Some(after_position) = record.after_position else {
        return false;
    };
    history["items"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["type"] == "user_message"
                && item["creationSource"] == "mcp"
                && item["sourceThreadId"] == record.message.thread_id
                && item["text"] == record.message.text
                && item["textTruncated"] == false
                && item["messageId"].as_str().is_some_and(|id| !id.is_empty())
                && item["position"]
                    .as_i64()
                    .is_some_and(|position| position > after_position)
        })
    })
}

/// The structured payload of a `tools/call` result, or T3's failure.
fn tool_result(result: Value) -> GatewayResult<Value> {
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        })
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str);
    let payload = result
        .get("structuredContent")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| text.and_then(|text| serde_json::from_str(text).ok()));
    if result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let failure = payload.as_ref().map(|payload| {
            payload
                .get("error")
                .or_else(|| payload.get("failure"))
                .unwrap_or(payload)
        });
        let field = |name: &str| {
            failure
                .and_then(|failure| failure.get(name))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        return Err(GatewayError::Tool {
            code: field("code").unwrap_or_else(|| "error".into()),
            message: field("message")
                .or(text.map(str::to_owned))
                .unwrap_or_default(),
        });
    }
    payload.ok_or_else(|| GatewayError::Protocol("tool result without content".into()))
}

/// The JSON-RPC message with `id` in a `text/event-stream` body.
fn reply_from_events(mut body: impl BufRead, id: &Value) -> GatewayResult<Option<Value>> {
    let mut data = Vec::new();
    loop {
        let mut line = String::new();
        let read = body
            .read_line(&mut line)
            .map_err(|error| GatewayError::Unreachable(error.to_string()))?;
        if read == 0 {
            return Ok(None);
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if let Ok(message) = serde_json::from_str::<Value>(&data.join("\n")) {
                if message.get("id") == Some(id) {
                    return Ok(Some(message));
                }
            }
            data.clear();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value).to_owned());
        }
    }
}

fn snippet(text: &str) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(200) {
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
        None => trimmed.to_owned(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
