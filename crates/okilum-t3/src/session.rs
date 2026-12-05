//! [`ManagerGateway`] over an explicitly paired native bearer, with the legacy
//! browser-session adapter retained for transport compatibility tests.
//!
//! The shell uses `SessionGateway::native` on Linux and macOS; that path never
//! reads cookies. Native absence permits the separate MCP fallback, while a
//! refused/expired native grant remains visible and cannot switch audiences.
//!
//! Legacy transport: the browser-session cookie
//! the Manager panel's web view signed in with (#1627).
//!
//! The Manager panel is T3's web app in a web view. Pairing it ("Okilum
//! Sprint M4" in T3's client list) gives that web view a session cookie and
//! nothing else: no OAuth token reaches the keychain, and T3's `/mcp`
//! accepts only MCP client sessions. Project reads and icon writes therefore
//! go where T3's web app sends them, `GET /api/projects` and
//! `POST /api/projects/mutate` (`project.update`), with the same cookie.
//! Read-only Board thread summaries use its `GET /api/orchestration/shell`.
//! The cookie is read from the web view's store on the first call (the
//! panel need not be open) and again after T3 refuses it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::environment::Environment;
use crate::gateway::{GatewayError, GatewayResult, GatewayStatus, ManagerGateway};
use crate::types::{
    Capabilities, ModelSelection, OutgoingMessage, Project, SendReceipt, ThreadConfiguration,
    ThreadPage, ThreadQuery, ThreadSummary,
};
mod threads;

/// How long connecting may take: reading the cookie store, then asking T3
/// which cookie is a live session.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// T3 names its session cookie `t3_session` or `t3_session_<instance>`.
const COOKIE_PREFIX: &str = "t3_session";

/// One cookie from the web view's store. The value is a session secret:
/// `Debug` does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionCookie {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for SessionCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCookie")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .finish()
    }
}

/// Where the paired session lives: on macOS the Manager web view's cookie
/// store. Called off the UI thread; must return within `timeout`.
pub trait SessionSource: Send + Sync {
    fn cookies(&self, host: &str, timeout: Duration) -> anyhow::Result<Vec<SessionCookie>>;
}

/// No paired web view on this platform.
pub struct NoSessionSource;

impl SessionSource for NoSessionSource {
    fn cookies(&self, _: &str, _: Duration) -> anyhow::Result<Vec<SessionCookie>> {
        Ok(Vec::new())
    }
}

pub struct SessionGateway {
    env: Environment,
    http: Client,
    access: crate::NetworkAccess,
    source: Arc<dyn SessionSource>,
    /// The cookie T3 accepted last; `None` until the first call connects.
    active: Mutex<Option<SessionCookie>>,
    observed: Mutex<Option<GatewayStatus>>,
    /// Native mode never consults a browser store, including when unpaired.
    native: Option<Option<crate::stream::NativeToken>>,
}

/// Why a request with one cookie failed.
enum Failure {
    /// 401: T3 does not (or no longer) know this session.
    Refused,
    Gateway(GatewayError),
}

impl SessionGateway {
    pub fn new(env: Environment, source: Arc<dyn SessionSource>) -> anyhow::Result<Self> {
        let http = crate::network::builder(&env.origin(), Duration::from_secs(30))?
            .connect_timeout(CONNECT_TIMEOUT)
            // A session cookie must not follow a redirect to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            env,
            http,
            access: crate::NetworkAccess::current(),
            source,
            active: Mutex::new(None),
            observed: Mutex::new(None),
            native: None,
        })
    }

    /// Board, Projects and icons share the explicitly paired native bearer.
    /// An absent bearer permits the separate MCP fallback; a refused one does not.
    pub fn native(
        env: Environment,
        token: Option<crate::stream::NativeToken>,
    ) -> anyhow::Result<Self> {
        let mut gateway = Self::new(env, Arc::new(NoSessionSource))?;
        gateway.native = Some(token);
        Ok(gateway)
    }

    pub fn with_access(mut self, access: crate::NetworkAccess) -> Self {
        self.access = access;
        self
    }

    pub fn environment(&self) -> &Environment {
        &self.env
    }

    /// Whether Okilum holds a paired session for this server, connecting
    /// now if it has not yet. Errors as [`ManagerGateway`] calls report them.
    pub fn connect(&self) -> GatewayResult<()> {
        if !self.access.allowed() {
            return Err(GatewayError::NotConnected);
        }
        if self.native.is_some() {
            return self.list_projects().map(drop);
        }
        self.session().map(drop)
    }

    fn not_paired(&self) -> GatewayError {
        GatewayError::NotPaired {
            origin: self.env.origin(),
        }
    }

    fn observe(&self, result: &GatewayResult<impl Sized>) {
        let status = match result {
            Ok(_) => None,
            Err(GatewayError::NotPaired { .. }) => Some(GatewayStatus::NotConnected),
            Err(GatewayError::Revoked) => Some(GatewayStatus::Revoked),
            Err(GatewayError::Expired) => Some(GatewayStatus::Expired),
            Err(GatewayError::Unreachable(detail)) => Some(GatewayStatus::Unreachable {
                detail: detail.clone(),
            }),
            Err(_) => return,
        };
        *self.observed.lock().unwrap() = status;
    }

    /// The accepted cookie, reading the store and asking T3 when none is.
    fn session(&self) -> GatewayResult<SessionCookie> {
        if !self.access.allowed() {
            return Err(GatewayError::NotConnected);
        }
        if let Some(cookie) = self.active.lock().unwrap().clone() {
            return Ok(cookie);
        }
        let host = self.env.host();
        let cookies = self
            .source
            .cookies(&host, CONNECT_TIMEOUT)
            .map_err(|error| {
                GatewayError::Unreachable(format!("the T3 session store: {error:#}"))
            })?;
        let mut candidates: Vec<SessionCookie> = cookies
            .into_iter()
            .filter(|cookie| {
                cookie.name == COOKIE_PREFIX
                    || cookie
                        .name
                        .strip_prefix(COOKIE_PREFIX)
                        .is_some_and(|rest| rest.starts_with('_'))
            })
            .filter(|cookie| !cookie.value.is_empty())
            .collect();
        // The instance cookie before the legacy one.
        candidates.sort_by_key(|cookie| cookie.name == COOKIE_PREFIX);
        let mut refused = false;
        for cookie in candidates {
            match self.authenticated(&cookie) {
                Ok(true) => {
                    *self.active.lock().unwrap() = Some(cookie.clone());
                    return Ok(cookie);
                }
                Ok(false) => refused = true,
                Err(error) => return Err(error),
            }
        }
        Err(if refused {
            GatewayError::Revoked
        } else {
            self.not_paired()
        })
    }

    /// T3's own word on a cookie: `GET /api/auth/session`.
    fn authenticated(&self, cookie: &SessionCookie) -> GatewayResult<bool> {
        if !self.access.allowed() {
            return Err(GatewayError::NotConnected);
        }
        #[derive(Deserialize)]
        struct State {
            authenticated: bool,
        }
        let response = self
            .http
            .get(self.env.endpoint("/api/auth/session"))
            .timeout(CONNECT_TIMEOUT)
            .header(ACCEPT, "application/json")
            .header(COOKIE, cookie_header(cookie))
            .send()
            .map_err(|error| GatewayError::Unreachable(error.without_url().to_string()))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Ok(false);
        }
        let response = refusal(response).map_err(|failure| match failure {
            Failure::Refused => GatewayError::Revoked,
            Failure::Gateway(error) => error,
        })?;
        let state: State = response
            .json()
            .map_err(|error| GatewayError::Protocol(format!("/api/auth/session: {error}")))?;
        Ok(state.authenticated)
    }

    /// One request with the session; a refused cookie is read again from
    /// the store once (the panel may have signed in since).
    /// One `project.update` through T3's web app's own project mutation
    /// route; T3 answers with the project as committed.
    fn update_project(&self, command: &Value) -> GatewayResult<Project> {
        let url = self.env.endpoint("/api/projects/mutate");
        let value = self.send(true, || {
            self.http
                .post(url.clone())
                .header(CONTENT_TYPE, "application/json")
                .body(command.to_string())
        })?;
        serde_json::from_value(value)
            .map_err(|error| GatewayError::Protocol(format!("/api/projects/mutate: {error}")))
    }

    fn send(
        &self,
        write: bool,
        request: impl Fn() -> reqwest::blocking::RequestBuilder,
    ) -> GatewayResult<Value> {
        if let Some(token) = &self.native {
            let result = (|| {
                if !self.access.allowed() {
                    return Err(GatewayError::NotConnected);
                }
                let token = token.as_ref().ok_or_else(|| self.not_paired())?;
                let request = request().header(ACCEPT, "application/json");
                let response = token
                    .authenticate(&self.env, request, write)
                    .map_err(|error| match error {
                        crate::stream::StreamError::Expired => GatewayError::Expired,
                        _ => GatewayError::Protocol(error.to_string()),
                    })?
                    .send()
                    .map_err(|error| GatewayError::Unreachable(error.without_url().to_string()))?;
                let response = refusal(response).map_err(|failure| match failure {
                    Failure::Refused => GatewayError::Revoked,
                    Failure::Gateway(error) => error,
                })?;
                response
                    .json()
                    .map_err(|error| GatewayError::Protocol(error.to_string()))
            })();
            self.observe(&result);
            return result;
        }
        let result = (|| {
            for _ in 0..2 {
                let cookie = self.session()?;
                if !self.access.allowed() {
                    return Err(GatewayError::NotConnected);
                }
                let response = request()
                    .header(ACCEPT, "application/json")
                    .header(COOKIE, cookie_header(&cookie))
                    .send()
                    .map_err(|error| GatewayError::Unreachable(error.without_url().to_string()))?;
                match refusal(response) {
                    Ok(response) => {
                        return response
                            .json()
                            .map_err(|error| GatewayError::Protocol(error.to_string()))
                    }
                    Err(Failure::Refused) => *self.active.lock().unwrap() = None,
                    Err(Failure::Gateway(error)) => return Err(error),
                }
            }
            Err(GatewayError::Revoked)
        })();
        self.observe(&result);
        result
    }

    fn projects(&self) -> GatewayResult<Vec<Project>> {
        #[derive(Deserialize)]
        struct Snapshot {
            projects: Vec<Value>,
        }
        let value = self.send(false, || self.http.get(self.env.endpoint("/api/projects")))?;
        let snapshot: Snapshot = serde_json::from_value(value)
            .map_err(|error| GatewayError::Protocol(format!("/api/projects: {error}")))?;
        snapshot
            .projects
            .into_iter()
            // A deleted project stays in T3's snapshot with `deletedAt`.
            .filter(|project| project.get("deletedAt").is_none_or(Value::is_null))
            .map(|project| {
                serde_json::from_value(project)
                    .map_err(|error| GatewayError::Protocol(format!("/api/projects: {error}")))
            })
            .collect()
    }
}

fn cookie_header(cookie: &SessionCookie) -> String {
    format!("{}={}", cookie.name, cookie.value)
}

/// A successful response, or what T3 said when it refused.
fn refusal(response: reqwest::blocking::Response) -> Result<reqwest::blocking::Response, Failure> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(Failure::Refused);
    }
    let text = response.text().unwrap_or_default();
    Err(Failure::Gateway(t3_refusal(status.as_u16(), &text)))
}

/// T3's HTTP API errors are tagged JSON: `code` and a `reason`, a
/// `requiredScope` or a `message`.
fn t3_refusal(status: u16, text: &str) -> GatewayError {
    let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let field = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
    let code = field("code")
        .or_else(|| field("_tag"))
        .unwrap_or_else(|| format!("http_{status}"));
    let message = field("message")
        .or_else(|| field("reason"))
        .or_else(|| field("requiredScope").map(|scope| format!("needs the {scope} scope")))
        .unwrap_or_else(|| {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                format!("HTTP {status}")
            } else {
                trimmed.chars().take(200).collect()
            }
        });
    GatewayError::Tool { code, message }
}

fn unsupported<T>(what: &str) -> GatewayResult<T> {
    Err(GatewayError::Protocol(format!(
        "the paired T3 session does not {what}"
    )))
}

impl ManagerGateway for SessionGateway {
    fn status(&self) -> GatewayStatus {
        if let Some(status) = self.observed.lock().unwrap().clone() {
            return status;
        }
        if let Some(token) = &self.native {
            return match token {
                None => GatewayStatus::NotConnected,
                Some(token) if token.expires_at() <= crate::unix_now() => GatewayStatus::Expired,
                Some(token)
                    if token.expires_at().saturating_sub(crate::unix_now())
                        <= crate::EXPIRES_SOON_SECS =>
                {
                    GatewayStatus::ExpiresSoon {
                        expires_at: token.expires_at(),
                    }
                }
                Some(token) => GatewayStatus::Connected {
                    expires_at: token.expires_at(),
                },
            };
        }
        if self.active.lock().unwrap().is_some() {
            // The cookie's lifetime is T3's to know; it renews in the panel.
            GatewayStatus::Connected { expires_at: 0 }
        } else {
            GatewayStatus::NotConnected
        }
    }

    fn server_identity(&self) -> GatewayResult<crate::ServerIdentity> {
        crate::projects::browser_identity(&self.env)
            .map_err(|error| GatewayError::Unreachable(format!("{error:#}")))
    }

    fn project_stream_client(
        &self,
    ) -> crate::stream::StreamResult<Option<crate::stream::NativeClient>> {
        let Some(Some(token)) = &self.native else {
            return Ok(None);
        };
        Ok(Some(
            crate::stream::NativeClient::new(
                self.env.clone(),
                token.clone(),
                Duration::from_secs(60),
            )?
            .with_access(self.access.clone()),
        ))
    }

    fn list_projects(&self) -> GatewayResult<Vec<Project>> {
        self.projects()
    }

    fn linked_environments(&self) -> GatewayResult<Vec<crate::LinkedEnvironment>> {
        let Some(client) = self.project_stream_client().map_err(|error| match error {
            crate::stream::StreamError::Expired => GatewayError::Expired,
            crate::stream::StreamError::PairingRequired => self.not_paired(),
            other => GatewayError::Unreachable(other.to_string()),
        })?
        else {
            return Err(GatewayError::Unsupported {
                tool: "t3_environment_links".into(),
            });
        };
        client.linked_environments().map_err(|error| match error {
            crate::stream::StreamError::Expired => GatewayError::Expired,
            crate::stream::StreamError::PairingRequired => self.not_paired(),
            crate::stream::StreamError::Rejected => GatewayError::Unsupported {
                tool: "peerLinks.list".into(),
            },
            other => GatewayError::Unreachable(other.to_string()),
        })
    }

    fn read_project(&self, project_id: &str) -> GatewayResult<Project> {
        self.projects()?
            .into_iter()
            .find(|project| project.id == project_id)
            .ok_or_else(|| GatewayError::Tool {
                code: "project_not_found".into(),
                message: format!("T3 has no project {project_id}"),
            })
    }

    /// T3's web app's own icon save: `project.update` with `projectIcon`
    /// (`null` resets it); omitted fields stay as they are.
    fn set_project_icon(
        &self,
        project_id: &str,
        icon: Option<&crate::projects::icon::ProjectIcon>,
    ) -> GatewayResult<Project> {
        let command = json!({
            "type": "project.update",
            "commandId": uuid::Uuid::new_v4().to_string(),
            "projectId": project_id,
            "projectIcon": icon,
        });
        let url = self.env.endpoint("/api/projects/mutate");
        let value = self.send(true, || {
            self.http
                .post(url.clone())
                .header(CONTENT_TYPE, "application/json")
                .body(command.to_string())
        })?;
        let project: Project = serde_json::from_value(value)
            .map_err(|error| GatewayError::Protocol(format!("/api/projects/mutate: {error}")))?;
        if project.id != project_id || project.project_icon.as_ref() != icon {
            return Err(GatewayError::Protocol(
                "T3 did not keep the project icon".into(),
            ));
        }
        Ok(project)
    }

    /// `project.update` with only `trackFolders` (#3400).
    fn track_folder(&self, project_id: &str, path: &str, name: &str) -> GatewayResult<Project> {
        let project = self.update_project(&tracked_folders_command(
            project_id,
            Some((path, name)),
            None,
        ))?;
        if project.id != project_id || !tracks(&project, path) {
            return Err(GatewayError::Protocol(
                "T3 did not keep the tracked folder".into(),
            ));
        }
        Ok(project)
    }

    /// `project.update` with only `untrackFolders` (#3400).
    fn untrack_folder(&self, project_id: &str, path: &str) -> GatewayResult<Project> {
        let project =
            self.update_project(&tracked_folders_command(project_id, None, Some(path)))?;
        if project.id != project_id || tracks(&project, path) {
            return Err(GatewayError::Protocol("T3 still tracks the folder".into()));
        }
        Ok(project)
    }

    /// T3's web app's own «Add project»: `project.create` with a new
    /// project id. T3 answers with the project it registered.
    fn create_project(&self, title: &str, workspace_root: &str) -> GatewayResult<Project> {
        let project_id = uuid::Uuid::new_v4().to_string();
        let command = json!({
            "type": "project.create",
            "commandId": uuid::Uuid::new_v4().to_string(),
            "projectId": project_id,
            "title": title,
            "workspaceRoot": workspace_root,
        });
        let url = self.env.endpoint("/api/projects/mutate");
        let value = self.send(true, || {
            self.http
                .post(url.clone())
                .header(CONTENT_TYPE, "application/json")
                .body(command.to_string())
        })?;
        let project: Project = serde_json::from_value(value)
            .map_err(|error| GatewayError::Protocol(format!("/api/projects/mutate: {error}")))?;
        if project.id != project_id {
            return Err(GatewayError::Protocol(
                "T3 answered the new project with another project".into(),
            ));
        }
        Ok(project)
    }

    fn list_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        // Required by T3's orchestration route schema, independently of the
        // browser-session cookie. Projects uses a different header contract.
        let value = self
            .send(false, || {
                self.http
                    .get(self.env.endpoint("/api/orchestration/shell"))
                    .header("x-t3-orchestration-protocol", "2")
            })
            .map_err(|error| match error {
                GatewayError::Tool { code, message } => GatewayError::Tool {
                    code,
                    message: format!("GET /api/orchestration/shell (protocol 2): {message}"),
                },
                other => other,
            })?;
        threads::read(value, project_id)
    }

    fn read_thread(&self, _: &ThreadQuery) -> GatewayResult<ThreadPage> {
        unsupported("read threads")
    }

    fn send_message(&self, _: &OutgoingMessage) -> GatewayResult<SendReceipt> {
        unsupported("send messages")
    }

    fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
        unsupported("read pending requests")
    }

    fn capabilities(&self) -> GatewayResult<Capabilities> {
        unsupported("read capabilities")
    }

    fn thread_configuration(&self, _: &str) -> GatewayResult<ThreadConfiguration> {
        unsupported("read thread configuration")
    }

    fn configure_model(&self, _: &str, _: &ModelSelection) -> GatewayResult<ThreadConfiguration> {
        unsupported("configure models")
    }
}

/// The `project.update` command that changes only the tracked folders:
/// T3 applies `trackFolders`/`untrackFolders` to the list it has, so a
/// concurrent edit elsewhere is not undone and no other setting is sent.
pub(crate) fn tracked_folders_command(
    project_id: &str,
    track: Option<(&str, &str)>,
    untrack: Option<&str>,
) -> Value {
    let mut command = json!({
        "type": "project.update",
        "commandId": uuid::Uuid::new_v4().to_string(),
        "projectId": project_id,
    });
    if let Some((path, name)) = track {
        command["trackFolders"] = json!([{ "path": path, "name": name }]);
    }
    if let Some(path) = untrack {
        command["untrackFolders"] = json!([path]);
    }
    command
}

/// Compare the path spelling T3 returns with the slash-separated request.
/// Recognize Windows paths even when Okilum is running on a different OS.
pub(crate) fn tracks(project: &Project, path: &str) -> bool {
    project
        .tracked_folders
        .iter()
        .flatten()
        .any(|folder| same_tracked_path(&folder.path, path))
}

fn same_tracked_path(left: &str, right: &str) -> bool {
    let windows = |path: &str| {
        path.starts_with(r"\\")
            || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
    };
    if windows(left) || windows(right) {
        return left.replace('\\', "/").trim_end_matches('/')
            == right.replace('\\', "/").trim_end_matches('/');
    }
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

/// The gateway the Projects page and the icon dialog use for one saved T3
/// connection: project/icon operations and read-only summaries over the paired
/// native bearer. The legacy session adapter remains available to library callers.
/// MCP serves these operations only when the paired credential is absent.
pub struct PairedGateway {
    session: SessionGateway,
    mcp: Arc<dyn ManagerGateway>,
}

impl PairedGateway {
    pub fn new(session: SessionGateway, mcp: Arc<dyn ManagerGateway>) -> Self {
        Self { session, mcp }
    }

    fn mcp_ready(&self) -> bool {
        matches!(
            self.mcp.status(),
            GatewayStatus::Connected { .. } | GatewayStatus::ExpiresSoon { .. }
        )
    }

    /// The session's answer, or MCP's when there is no paired session.
    fn projects_call<T>(
        &self,
        session: impl FnOnce(&SessionGateway) -> GatewayResult<T>,
        mcp: impl FnOnce(&dyn ManagerGateway) -> GatewayResult<T>,
    ) -> GatewayResult<T> {
        match session(&self.session) {
            Err(GatewayError::NotPaired { .. }) if self.mcp_ready() => mcp(&*self.mcp),
            Err(GatewayError::NotPaired { .. }) if self.session.native.is_some() => {
                Err(GatewayError::NotConnected)
            }
            result => result,
        }
    }
}

impl ManagerGateway for PairedGateway {
    fn start_manager(&self, project_id: &str, title: &str, message: &str) -> GatewayResult<String> {
        self.mcp.start_manager(project_id, title, message)
    }

    /// The paired session's status, unless the MCP token runs out first.
    /// Thread reads, chat and Now's «Waiting for me» still go through MCP, and
    /// T3 issues that token for 30 days with no refresh grant. Reporting only
    /// the native session hid its expiry: no renewal warning, then every
    /// MCP read failed while the connection still showed as connected.
    fn status(&self) -> GatewayStatus {
        if !matches!(self.session.native, Some(Some(_))) {
            return self.mcp.status();
        }
        let native = self.session.status();
        let usable = |status: &GatewayStatus| {
            matches!(
                status,
                GatewayStatus::Connected { .. } | GatewayStatus::ExpiresSoon { .. }
            )
        };
        if !usable(&native) {
            return native;
        }
        match self.mcp.status() {
            GatewayStatus::Expired => GatewayStatus::Expired,
            GatewayStatus::ExpiresSoon { expires_at: mcp } => GatewayStatus::ExpiresSoon {
                expires_at: match native {
                    GatewayStatus::ExpiresSoon { expires_at } => expires_at.min(mcp),
                    _ => mcp,
                },
            },
            _ => native,
        }
    }

    /// The earlier of the two deadlines; either one alone when the other
    /// credential is absent.
    fn token_expires_at(&self) -> Option<u64> {
        let native = match &self.session.native {
            Some(Some(token)) => Some(token.expires_at()),
            _ => None,
        };
        match (native, self.mcp.token_expires_at()) {
            (Some(native), Some(mcp)) => Some(native.min(mcp)),
            (native, mcp) => native.or(mcp),
        }
    }

    fn server_identity(&self) -> GatewayResult<crate::ServerIdentity> {
        if matches!(self.session.native, Some(Some(_))) {
            return self.session.server_identity();
        }
        self.mcp.server_identity()
    }

    fn picker_projects(&self) -> GatewayResult<Vec<Project>> {
        // Read t3_project_list when an MCP session is available. A native-only
        // pairing can read the same project service with its own audience.
        if self
            .mcp
            .token_expires_at()
            .is_some_and(|expiry| expiry > crate::unix_now())
        {
            return self.mcp.list_projects().or_else(|error| {
                if matches!(self.session.native, Some(Some(_))) {
                    self.session.list_projects()
                } else {
                    Err(error)
                }
            });
        }
        self.list_projects()
    }

    fn linked_environments(&self) -> GatewayResult<Vec<crate::LinkedEnvironment>> {
        match self.mcp.linked_environments() {
            Ok(links) => Ok(links),
            Err(
                GatewayError::NotConnected
                | GatewayError::NotPaired { .. }
                | GatewayError::Expired
                | GatewayError::Revoked,
            ) if matches!(self.session.native, Some(Some(_))) => self.session.linked_environments(),
            Err(error) => Err(error),
        }
    }

    fn linked_projects(&self, environment_id: &str) -> GatewayResult<Vec<Project>> {
        self.mcp.linked_projects(environment_id)
    }

    fn linked_threads(&self, environment_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        self.mcp.linked_threads(environment_id)
    }

    fn manager_operation_scope(&self, environment: Option<&str>) -> GatewayResult<String> {
        self.mcp.manager_operation_scope(environment)
    }

    fn prepare_linked_message(
        &self,
        environment_id: &str,
        project_id: &str,
        thread_id: &str,
        retained_scope: Option<&str>,
    ) -> GatewayResult<crate::LinkedMessageRoute<'_>> {
        self.mcp
            .prepare_linked_message(environment_id, project_id, thread_id, retained_scope)
    }

    fn linked_message_visible(
        &self,
        environment_id: &str,
        project_id: &str,
        record: &crate::chat::MessageRecord,
    ) -> GatewayResult<bool> {
        self.mcp
            .linked_message_visible(environment_id, project_id, record)
    }

    fn verify_manager_target(
        &self,
        environment: Option<&str>,
        project: &str,
        thread: &str,
    ) -> GatewayResult<()> {
        self.mcp.verify_manager_target(environment, project, thread)
    }

    fn create_empty_manager(
        &self,
        environment: Option<&str>,
        project: &str,
        title: &str,
        request: &str,
        scope: &str,
    ) -> GatewayResult<String> {
        self.mcp
            .create_empty_manager(environment, project, title, request, scope)
    }

    fn project_stream_client(
        &self,
    ) -> crate::stream::StreamResult<Option<crate::stream::NativeClient>> {
        self.session.project_stream_client()
    }

    fn list_projects(&self) -> GatewayResult<Vec<Project>> {
        self.projects_call(|s| s.list_projects(), |m| m.list_projects())
    }

    fn read_project(&self, project_id: &str) -> GatewayResult<Project> {
        self.projects_call(
            |s| s.read_project(project_id),
            |m| m.read_project(project_id),
        )
    }

    fn set_project_icon(
        &self,
        project_id: &str,
        icon: Option<&crate::projects::icon::ProjectIcon>,
    ) -> GatewayResult<Project> {
        self.projects_call(
            |s| s.set_project_icon(project_id, icon),
            |m| m.set_project_icon(project_id, icon),
        )
    }

    fn track_folder(&self, project_id: &str, path: &str, name: &str) -> GatewayResult<Project> {
        self.projects_call(
            |s| s.track_folder(project_id, path, name),
            |m| m.track_folder(project_id, path, name),
        )
    }

    fn untrack_folder(&self, project_id: &str, path: &str) -> GatewayResult<Project> {
        self.projects_call(
            |s| s.untrack_folder(project_id, path),
            |m| m.untrack_folder(project_id, path),
        )
    }

    fn create_project(&self, title: &str, workspace_root: &str) -> GatewayResult<Project> {
        self.projects_call(
            |s| s.create_project(title, workspace_root),
            |m| m.create_project(title, workspace_root),
        )
    }

    fn picker_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        self.projects_call(
            |s| s.picker_threads(project_id),
            |m| m.picker_threads(project_id),
        )
    }

    fn list_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        self.projects_call(
            |s| s.list_threads(project_id),
            |m| m.list_threads(project_id),
        )
    }

    fn read_thread(&self, query: &ThreadQuery) -> GatewayResult<ThreadPage> {
        self.mcp.read_thread(query)
    }

    fn send_message(&self, message: &OutgoingMessage) -> GatewayResult<SendReceipt> {
        self.mcp.send_message(message)
    }

    fn pending_requests(&self, thread_id: &str) -> GatewayResult<Vec<String>> {
        self.mcp.pending_requests(thread_id)
    }

    fn pending_request_questions(
        &self,
        thread_id: &str,
        request_id: &str,
    ) -> GatewayResult<Vec<crate::PendingQuestion>> {
        self.mcp.pending_request_questions(thread_id, request_id)
    }

    fn respond_pending_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &Value,
    ) -> GatewayResult<()> {
        self.mcp
            .respond_pending_request(thread_id, request_id, answers)
    }

    fn capabilities(&self) -> GatewayResult<Capabilities> {
        self.mcp.capabilities()
    }

    fn thread_configuration(&self, thread_id: &str) -> GatewayResult<ThreadConfiguration> {
        self.mcp.thread_configuration(thread_id)
    }

    fn configure_model(
        &self,
        thread_id: &str,
        selection: &ModelSelection,
    ) -> GatewayResult<ThreadConfiguration> {
        self.mcp.configure_model(thread_id, selection)
    }
}

#[cfg(test)]
mod tests;
