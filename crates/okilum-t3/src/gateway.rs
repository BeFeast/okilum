use crate::types::{
    Capabilities, ModelSelection, OutgoingMessage, Project, SendReceipt, ThreadConfiguration,
    ThreadPage, ThreadQuery, ThreadSummary,
};

/// What the UI shows about the connection to an environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayStatus {
    /// No token: the user has not connected this environment yet.
    NotConnected,
    Connected {
        expires_at: u64,
    },
    ExpiresSoon {
        expires_at: u64,
    },
    /// The token's lifetime is over; reconnect.
    Expired,
    /// The server refused the token (revoked on the server).
    Revoked,
    /// The last request did not reach the server.
    Unreachable {
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayError {
    NotConnected,
    /// No T3 session from the Manager panel's sign-in for this server.
    NotPaired {
        origin: String,
    },
    Expired,
    Revoked,
    /// A 401 explicitly identifying a rejected MCP credential. Only this
    /// server verdict permits reconnect to fall back to a new OAuth flow.
    InvalidCredential,
    Unreachable(String),
    /// T3 refused the operation; `code` is T3's failure code, for example
    /// `capability_denied` or `thread_not_found`.
    Tool {
        code: String,
        message: String,
    },
    /// A required Manager read/send capability is missing from tools/list.
    Compatibility {
        tool: String,
    },
    /// Only the feature using this optional tool is unavailable.
    Unsupported {
        tool: String,
    },
    /// The server answered something this client does not understand.
    Protocol(String),
}

impl GatewayError {
    /// Failures that prove T3 did not run the command. A transport error, an
    /// unreadable reply or any other T3 failure code proves nothing.
    pub(crate) fn refused_before_dispatch(&self) -> bool {
        match self {
            GatewayError::NotConnected
            | GatewayError::NotPaired { .. }
            | GatewayError::Expired
            | GatewayError::Revoked
            | GatewayError::InvalidCredential
            | GatewayError::Compatibility { .. }
            | GatewayError::Unsupported { .. } => true,
            GatewayError::Tool { code, .. } => {
                matches!(code.as_str(), "capability_denied" | "forbidden")
            }
            GatewayError::Unreachable(_) | GatewayError::Protocol(_) => false,
        }
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayError::NotConnected => write!(f, "not connected to T3"),
            GatewayError::NotPaired { origin } => write!(
                f,
                "Okilum is not signed in to T3 at {origin}: open the Manager panel and sign in there"
            ),
            GatewayError::Expired => write!(
                f,
                "the T3 sign-in has expired; choose Sign in in Settings › Agents and T3"
            ),
            GatewayError::Revoked => write!(f, "T3 refused the token; it was revoked"),
            GatewayError::InvalidCredential => write!(f, "T3 rejected the saved MCP credential; sign in again"),
            GatewayError::Unreachable(detail) => write!(f, "T3 is unreachable: {detail}"),
            GatewayError::Tool { code, message } => write!(f, "T3 refused ({code}): {message}"),
            GatewayError::Compatibility { tool } => write!(f, "This T3 server is incompatible: required tool '{tool}' is missing"),
            GatewayError::Unsupported { tool } => write!(f, "This feature is unavailable: T3 does not provide '{tool}'"),
            GatewayError::Protocol(detail) => write!(f, "unexpected answer from T3: {detail}"),
        }
    }
}

impl std::error::Error for GatewayError {}

pub type GatewayResult<T> = Result<T, GatewayError>;

/// A checked route with its original credential. Preparing it performs
/// only reads. The caller must retain the request ID before dispatching.
pub(crate) type LinkedMessageDispatch<'a> =
    Box<dyn FnOnce(&OutgoingMessage) -> GatewayResult<SendReceipt> + 'a>;

pub struct LinkedMessageRoute<'a> {
    pub(crate) scope: String,
    pub(crate) after_position: i64,
    pub(crate) dispatch: LinkedMessageDispatch<'a>,
}

/// The operations the Project tab needs from the server that runs an area's
/// manager. Calls block; run them off the UI thread.
pub trait ManagerGateway: Send + Sync {
    /// Explicit user action only. This launch is NOT idempotent; callers must
    /// persist intent before calling and retain uncertain outcomes.
    fn start_manager(&self, project_id: &str, title: &str, message: &str) -> GatewayResult<String> {
        let _ = (project_id, title, message);
        Err(GatewayError::Protocol(
            "This T3 connection cannot start managers".into(),
        ))
    }

    fn status(&self) -> GatewayStatus;

    /// Saved credential expiry, including an already-expired MCP credential.
    fn token_expires_at(&self) -> Option<u64> {
        match self.status() {
            GatewayStatus::Connected { expires_at } | GatewayStatus::ExpiresSoon { expires_at } => {
                Some(expires_at)
            }
            _ => None,
        }
    }

    fn server_identity(&self) -> GatewayResult<crate::ServerIdentity>;

    fn list_projects(&self) -> GatewayResult<Vec<Project>>;

    /// Bootstrap the picker, preferring the T3 project tool when available.
    fn picker_projects(&self) -> GatewayResult<Vec<Project>> {
        self.list_projects()
    }

    fn linked_environments(&self) -> GatewayResult<Vec<crate::LinkedEnvironment>> {
        Err(GatewayError::Unsupported {
            tool: "t3_environment_links".into(),
        })
    }

    fn linked_projects(&self, environment_id: &str) -> GatewayResult<Vec<Project>> {
        let _ = environment_id;
        Err(GatewayError::Unsupported {
            tool: "t3_project_list".into(),
        })
    }

    fn linked_threads(&self, environment_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        let _ = environment_id;
        Err(GatewayError::Unsupported {
            tool: "t3_thread_list".into(),
        })
    }

    /// T3 scopes forwarded request IDs to the MCP credential. A pending
    /// operation may only be retried with the credential that prepared it.
    fn manager_operation_scope(&self, _environment: Option<&str>) -> GatewayResult<String> {
        Err(GatewayError::NotConnected)
    }

    fn prepare_linked_message(
        &self,
        environment_id: &str,
        project_id: &str,
        thread_id: &str,
        retained_scope: Option<&str>,
    ) -> GatewayResult<LinkedMessageRoute<'_>> {
        let _ = (environment_id, project_id, thread_id, retained_scope);
        Err(GatewayError::Unsupported {
            tool: "t3_thread_send".into(),
        })
    }

    fn linked_message_visible(
        &self,
        environment_id: &str,
        project_id: &str,
        record: &crate::chat::MessageRecord,
    ) -> GatewayResult<bool> {
        let _ = (environment_id, project_id, record);
        Err(GatewayError::Unsupported {
            tool: "t3_thread_read".into(),
        })
    }

    fn verify_manager_target(
        &self,
        environment: Option<&str>,
        project: &str,
        thread: &str,
    ) -> GatewayResult<()> {
        let _ = (environment, project, thread);
        Err(GatewayError::Unsupported {
            tool: "t3_thread_read".into(),
        })
    }

    fn create_empty_manager(
        &self,
        environment: Option<&str>,
        project: &str,
        title: &str,
        request: &str,
        scope: &str,
    ) -> GatewayResult<String> {
        let _ = (environment, project, title, request, scope);
        Err(GatewayError::Unsupported {
            tool: "t3_thread_launch".into(),
        })
    }

    /// The native shell stream uses a separate, explicitly paired credential.
    fn project_stream_client(
        &self,
    ) -> crate::stream::StreamResult<Option<crate::stream::NativeClient>> {
        Ok(None)
    }

    /// One project, its `projectIcon` and `faviconPath` included.
    fn read_project(&self, project_id: &str) -> GatewayResult<Project> {
        let _ = project_id;
        Err(GatewayError::Protocol(
            "This T3 connection cannot read projects".into(),
        ))
    }

    /// Sets T3's `projectIcon`, or clears it with `None`, through T3's
    /// project service (the update T3's own icon dialog makes). Returns the
    /// project read back, which is what the UI shows.
    fn set_project_icon(
        &self,
        project_id: &str,
        icon: Option<&crate::projects::icon::ProjectIcon>,
    ) -> GatewayResult<Project> {
        let _ = (project_id, icon);
        Err(GatewayError::Protocol(
            "This T3 connection cannot change project icons".into(),
        ))
    }

    /// Adds `path` (absolute, on the T3 host) to the project's tracked
    /// folders under `name` (#3400): T3's `project.update` with
    /// `trackFolders`, applied to the list as the server has it, so nothing
    /// else about the project changes. Returns the project read back.
    fn track_folder(&self, project_id: &str, path: &str, name: &str) -> GatewayResult<Project> {
        let _ = (project_id, path, name);
        Err(GatewayError::Protocol(
            "This T3 connection cannot change tracked folders".into(),
        ))
    }

    /// Removes `path` from the project's tracked folders: `project.update`
    /// with `untrackFolders`. The folder itself is not touched.
    fn untrack_folder(&self, project_id: &str, path: &str) -> GatewayResult<Project> {
        let _ = (project_id, path);
        Err(GatewayError::Protocol(
            "This T3 connection cannot change tracked folders".into(),
        ))
    }

    /// Registers `workspace_root` (a directory on the T3 host) as a new T3
    /// project named `title` (#1475): T3's own `project.create`. The root
    /// must exist; T3 refuses a root it already has. Returns the project.
    fn create_project(&self, title: &str, workspace_root: &str) -> GatewayResult<Project> {
        let _ = (title, workspace_root);
        Err(GatewayError::Protocol(
            "This T3 connection cannot create projects".into(),
        ))
    }

    /// Project picker threads with user-wait state when available.
    fn picker_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>> {
        self.list_threads(project_id)
    }

    /// All threads of a project, subagents included.
    fn list_threads(&self, project_id: &str) -> GatewayResult<Vec<ThreadSummary>>;

    fn read_thread(&self, query: &ThreadQuery) -> GatewayResult<ThreadPage>;

    /// Idempotent per `message.client_request_id`.
    fn send_message(&self, message: &OutgoingMessage) -> GatewayResult<SendReceipt>;

    /// Ids of the thread's pending user questions (not approvals).
    fn pending_requests(&self, thread_id: &str) -> GatewayResult<Vec<String>>;

    /// The questions of one pending user-input request of `thread_id`.
    fn pending_request_questions(
        &self,
        thread_id: &str,
        request_id: &str,
    ) -> GatewayResult<Vec<crate::PendingQuestion>> {
        let _ = (thread_id, request_id);
        Err(GatewayError::Protocol(
            "This T3 connection cannot read pending questions".into(),
        ))
    }

    /// Answer a pending user question. This operation cannot grant permissions.
    fn respond_pending_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &serde_json::Value,
    ) -> GatewayResult<()> {
        let _ = (thread_id, request_id, answers);
        Err(GatewayError::Protocol(
            "This T3 connection cannot answer pending questions".into(),
        ))
    }

    /// The live provider and model catalog, and this client's runtime ceiling.
    fn capabilities(&self) -> GatewayResult<Capabilities>;

    fn thread_configuration(&self, thread_id: &str) -> GatewayResult<ThreadConfiguration>;

    /// Sets the thread's model and returns the configuration read back from
    /// the server, which is what the UI shows.
    fn configure_model(
        &self,
        thread_id: &str,
        selection: &ModelSelection,
    ) -> GatewayResult<ThreadConfiguration>;
}
