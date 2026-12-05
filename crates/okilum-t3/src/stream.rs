//! T3 protocol v2 transport for the Linux native client (#1787).
//!
//! A subscription stays open across chunks. Run blocking operations on a
//! background executor. The caller owns the projection and commits each chunk
//! before its ACK; reconnect uses only that committed projection's cursor.
//! No worker, timer, automatic sign-in, command retry, or projection is hidden
//! here. The Linux UI will adopt this boundary with the projection slice;
//! the existing MCP gateway and macOS webview keep their own credentials.

mod assets;
mod auth;
mod capabilities;
mod manager;
mod protocol;
pub use assets::{
    validate_attachments, AttachmentKind, AttachmentMetadata, ChatAttachment, MAX_ATTACHMENTS,
    MAX_FILE_BYTES, MAX_IMAGE_BYTES, MAX_TOTAL_IMAGE_BYTES,
};
pub use capabilities::{NativeEnvironmentCapabilities, NativeEnvironmentProfile};
pub mod thread_create;
pub mod turn_item;
pub use manager::{ManagerThread, ManagerThreadDetails};
pub mod model_catalog;
pub mod shell;

#[cfg(test)]
mod tests;

use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

use crate::Environment;

pub use auth::NativeToken;
pub use okilum_http::NetworkCause;
pub use protocol::ThreadUpdate;

/// Transport errors deliberately exclude HTTP bodies, socket URLs and peer
/// error payloads: each may echo a pairing token, bearer or ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamError {
    PairingRequired,
    Expired,
    WrongOrigin,
    MissingReadPermission,
    Http(u16),
    Unreachable,
    /// A network failure with a cause the user can act on (#1944): an
    /// untrusted certificate, the system proxy, proxy authentication or a
    /// timeout. Retried like `Unreachable`. Never `NetworkCause::Connection`.
    Network(NetworkCause),
    Protocol(&'static str),
    IncompatibleProtocol,
    Closed,
    Rejected,
    CommandUnconfirmed,
    CommandReceiptRejected,
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PairingRequired => write!(f, "Pair the native T3 client with this server; MCP sign-in cannot authorize WebSocket access"),
            Self::Expired => write!(f, "The native T3 session has expired; pair again"),
            Self::WrongOrigin => write!(f, "The native T3 session belongs to another server"),
            Self::MissingReadPermission => write!(f, "The native T3 session needs orchestration:read permission"),
            Self::Http(status) => write!(f, "T3 returned HTTP {status}"),
            Self::Unreachable => write!(f, "The T3 stream is unreachable"),
            Self::Network(NetworkCause::Certificate) => write!(f, "T3's TLS certificate is not trusted by this computer"),
            Self::Network(NetworkCause::Proxy) => write!(f, "The system proxy could not connect to T3"),
            Self::Network(NetworkCause::ProxyAuthentication) => write!(f, "The proxy requires authentication (HTTP 407); integrated proxy authentication is not supported"),
            Self::Network(NetworkCause::Timeout) => write!(f, "The connection to T3 timed out"),
            Self::Network(NetworkCause::Connection) => write!(f, "The T3 stream is unreachable"),
            Self::Protocol(detail) => write!(f, "Unexpected T3 stream response: {detail}"),
            Self::IncompatibleProtocol => write!(f, "This T3 server does not support orchestration protocol v2"),
            Self::Closed => write!(f, "The T3 stream closed; reconnect with the retained projection"),
            Self::Rejected => write!(f, "T3 refused the thread subscription; open the thread in T3"),
            Self::CommandUnconfirmed => write!(f, "T3 did not confirm command delivery"),
            Self::CommandReceiptRejected => write!(f, "T3 recorded a rejection for this command"),
        }
    }
}

impl std::error::Error for StreamError {}
pub type StreamResult<T> = Result<T, StreamError>;

// A transport error may carry a URL with a ticket or an HTTP body with a
// credential. Diagnostics report only a static local phase and timeout flag.
fn transport_failure(phase: &'static str, timeout: bool) -> StreamError {
    eprintln!("Native T3 transport failed: phase={phase}; timeout={timeout}");
    StreamError::Unreachable
}

/// As [`transport_failure`], keeping the typed cause from `error`'s chain.
/// Logs only the phase and cause, never the error text (it may hold a URL).
fn network_failure(phase: &'static str, error: &(dyn std::error::Error + 'static)) -> StreamError {
    let cause = okilum_http::classify(error);
    eprintln!("Native T3 transport failed: phase={phase}; cause={cause:?}");
    match cause {
        NetworkCause::Connection => StreamError::Unreachable,
        cause => StreamError::Network(cause),
    }
}

fn io_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

/// #1944: the TLS backend is chosen here, not by Cargo feature unification.
/// Windows: SChannel with the OS trust store (a corporate root CA installed
/// for TLS inspection is trusted, as for every okilum_http client).
/// macOS/Linux: rustls with bundled webpki roots, unchanged.
fn connector() -> StreamResult<Option<tungstenite::Connector>> {
    #[cfg(windows)]
    {
        native_tls::TlsConnector::new()
            .map(|connector| Some(tungstenite::Connector::NativeTls(connector)))
            .map_err(|_| transport_failure("TLS configuration", false))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// Belongs to a retained projection, not a durable delivery/replay ledger.
/// Discard it when discarding that projection. Its private fields prevent a
/// cursor from being constructed from an uncommitted or unrelated snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeCursor {
    origin: String,
    thread_id: String,
    sequence: u64,
}

impl ResumeCursor {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
}

/// Connect-phase timestamps captured while one subscription socket opens
/// (#2518). `Instant` shares one process clock, so a caller can subtract its
/// own connect start. Diagnostic only: no protocol or retry behavior.
#[derive(Clone, Copy, Debug)]
pub struct ConnectPhases {
    /// The authenticated `/api/auth/websocket-ticket` request completed.
    pub auth_done: Instant,
    /// The WebSocket upgrade finished: the socket is open.
    pub websocket_open: Instant,
}

/// Origin-bound native bearer, distinct from the MCP OAuth audience.
pub struct NativeClient {
    environment: Environment,
    token: NativeToken,
    http: reqwest::blocking::Client,
    timeout: Duration,
    access: crate::NetworkAccess,
}

impl NativeClient {
    /// Share the successfully installed native credential with Board/Projects
    /// immediately after pairing, without exposing its secret or opening a socket.
    pub fn project_gateway(
        &self,
        mcp: Option<Arc<dyn crate::ManagerGateway>>,
    ) -> anyhow::Result<Arc<dyn crate::ManagerGateway>> {
        let session =
            crate::SessionGateway::native(self.environment.clone(), Some(self.token.clone()))?
                .with_access(self.access.clone());
        let mcp = match mcp {
            Some(gateway) => gateway,
            None => Arc::new(
                crate::McpGateway::new(self.environment.clone(), None)?
                    .with_access(self.access.clone()),
            ),
        };
        Ok(Arc::new(crate::PairedGateway::new(session, mcp)))
    }

    /// Immutable server origin bound to this native credential/client.
    pub fn origin(&self) -> String {
        self.environment.origin()
    }

    /// Memory-only authenticated catalog scope. The serialized token includes
    /// the normalized origin; the key never exposes or persists the bearer.
    pub fn catalog_scope(&self) -> [u8; 32] {
        Sha256::digest(self.token.to_secret()).into()
    }

    pub fn history(
        &self,
        thread_id: &str,
        cursor: &str,
    ) -> StreamResult<crate::projection::HistoryPage> {
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        self.token.validate(&self.environment, crate::unix_now())?;
        auth::history(
            &self.http,
            &self.environment,
            &self.token,
            thread_id,
            cursor,
        )
    }
    pub fn linked_history(
        &self,
        environment_id: &str,
        thread_id: &str,
        cursor: &str,
    ) -> StreamResult<crate::projection::HistoryPage> {
        let reply = self.manager_rpc(
            "peerLinks.threadHistoryPage",
            json!({"environmentId":environment_id,"threadId":thread_id,"cursor":cursor}),
            false,
        )?;
        serde_json::from_value(reply)
            .map_err(|_| StreamError::Protocol("invalid linked history page"))
    }

    /// `timeout` bounds HTTP, connect, socket I/O and heartbeat waits. DNS
    /// resolution uses the platform resolver. Never call on the UI thread.
    pub fn new(
        environment: Environment,
        token: NativeToken,
        timeout: Duration,
    ) -> StreamResult<Self> {
        token.validate(&environment, crate::unix_now())?;
        if timeout.is_zero() {
            return Err(StreamError::Protocol("zero network timeout"));
        }
        let http = auth::http(&environment, timeout)?;
        Ok(Self {
            environment,
            token,
            http,
            timeout,
            access: crate::NetworkAccess::current(),
        })
    }

    pub fn with_access(mut self, access: crate::NetworkAccess) -> Self {
        self.access = access;
        self
    }

    /// Whether the app's module lease still permits this client to connect.
    pub fn access_allowed(&self) -> bool {
        self.access.allowed()
    }

    pub fn can_operate(&self) -> bool {
        self.access.allowed()
            && self.token.can_operate()
            && self
                .token
                .validate(&self.environment, crate::unix_now())
                .is_ok()
    }

    /// One bounded attempt on a dedicated RPC socket. The live subscription is
    /// never interrupted by command traffic. No implicit retry or MCP fallback.
    pub fn dispatch(&self, command: &crate::actions::Command) -> StreamResult<u64> {
        if matches!(&command.intent, crate::actions::Intent::Respond { attachments_by_question_id, .. }
            if !attachments_by_question_id.is_empty())
        {
            return Err(StreamError::Protocol(
                "question attachments require explicit environment capabilities",
            ));
        }
        self.dispatch_payload(&command.thread_id, command.wire()?)
    }

    /// Question responses use the same immutable native command and transport.
    /// Capabilities must come from the caller's confirmed environment profile;
    /// this method never reads config, uploads assets or silently retries.
    pub fn dispatch_with_question_attachments(
        &self,
        command: &crate::actions::Command,
        capabilities: &NativeEnvironmentCapabilities,
    ) -> StreamResult<u64> {
        let payload = command.wire()?;
        if let crate::actions::Intent::Respond {
            attachments_by_question_id,
            ..
        } = &command.intent
        {
            capabilities.validate_question_attachments(attachments_by_question_id)?;
        }
        self.dispatch_payload(&command.thread_id, payload)
    }

    /// Rename an explicitly selected empty thread without invoking a provider.
    /// The server's expectedEmpty guard refuses a thread that acquired a message
    /// or run after the caller inspected it. No automatic retry is performed.
    pub fn rename_thread(
        &self,
        thread_id: &str,
        command_id: &str,
        title: &str,
    ) -> StreamResult<u64> {
        if thread_id.trim().is_empty()
            || thread_id.trim() != thread_id
            || thread_id.len() > 512
            || thread_id.chars().any(char::is_control)
            || uuid::Uuid::parse_str(command_id).is_err()
            || title.trim().is_empty()
            || title.trim() != title
            || title.encode_utf16().count() > 512
            || title.chars().any(char::is_control)
        {
            return Err(StreamError::Protocol("invalid empty-thread rename"));
        }
        self.dispatch_payload(
            thread_id,
            json!({
                "type":"thread.metadata.update", "threadId":thread_id,
                "commandId":command_id, "title":title, "expectedEmpty":true,
            }),
        )
    }

    fn dispatch_payload(&self, thread_id: &str, payload: Value) -> StreamResult<u64> {
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        self.token.validate(&self.environment, crate::unix_now())?;
        if !self.token.can_operate() {
            return Err(StreamError::Protocol(
                "native session needs orchestration:operate permission",
            ));
        }
        let (socket, cancel, phases) = self.open_socket()?;
        let mut rpc = ThreadSubscription {
            socket,
            cancel,
            phases,
            origin: self.environment.origin(),
            thread_id: thread_id.to_owned(),
            cursor: None,
            closed: false,
            access: self.access.clone(),
        };
        let command_id = payload["commandId"].as_str().unwrap_or_default();
        rpc.send(json!({"_tag":"Request","id":"1","tag":"orchestration.dispatchCommand","payload":payload,"headers":[]}))?;
        let deadline = Instant::now() + self.timeout;
        loop {
            if Instant::now() >= deadline {
                return Err(StreamError::Closed);
            }
            let value: Value = match rpc.socket.read().map_err(|_| StreamError::Closed)? {
                Message::Text(text) => serde_json::from_str(&text)
                    .map_err(|_| StreamError::Protocol("invalid command response"))?,
                Message::Ping(_) => {
                    rpc.socket.flush().map_err(|_| StreamError::Closed)?;
                    continue;
                }
                Message::Pong(_) => continue,
                _ => return Err(StreamError::Closed),
            };
            match value["_tag"].as_str() {
                Some("Ping") => rpc.send(json!({"_tag":"Pong"}))?,
                Some("Pong") => {}
                Some("Exit") if value["requestId"] == "1" => {
                    let exit = &value["exit"];
                    if exit["_tag"] != "Success" {
                        return Err(if is_rejected_command_receipt(exit, command_id) {
                            StreamError::CommandReceiptRejected
                        } else {
                            StreamError::CommandUnconfirmed
                        });
                    }
                    return exit["value"]["sequence"]
                        .as_u64()
                        .filter(|v| *v <= 9_007_199_254_740_991)
                        .ok_or(StreamError::Protocol("invalid command acknowledgement"));
                }
                _ => return Err(StreamError::Protocol("unexpected command response")),
            }
        }
    }

    fn open_socket(
        &self,
    ) -> StreamResult<(
        WebSocket<MaybeTlsStream<TcpStream>>,
        TcpStream,
        ConnectPhases,
    )> {
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        let ticket = auth::ticket(&self.http, &self.environment, &self.token)?;
        let auth_done = Instant::now();
        let mut url = self.environment.endpoint("/ws");
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| StreamError::Protocol("socket scheme"))?;
        url.query_pairs_mut()
            .append_pair("orchestrationProtocol", "2")
            .append_pair("wsTicket", &ticket);
        let host = self.environment.host();
        let port = url.port_or_known_default().unwrap_or(80);
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        // #1944: the same Windows route as the ticket request (system/PAC
        // proxy; loopback and LAN/tailnet literals direct). PAC sees the
        // origin only, never the ticket query.
        let route = okilum_http::local_network_socket_route(&url).map_err(|error| {
            let error: &(dyn std::error::Error + 'static) = error.as_ref();
            network_failure("proxy discovery", error)
        })?;
        let (connect_host, connect_port) = match &route {
            okilum_http::SocketRoute::Direct => (host.clone(), port),
            okilum_http::SocketRoute::Proxy { host, port } => (host.clone(), *port),
        };
        let via_proxy = matches!(route, okilum_http::SocketRoute::Proxy { .. });
        // A proxy that cannot be resolved or reached is a proxy failure.
        let unreachable = |phase: &'static str| {
            if via_proxy {
                network_failure(phase, &okilum_http::TunnelError::Closed)
            } else {
                transport_failure(phase, false)
            }
        };
        let addresses = (connect_host.as_str(), connect_port)
            .to_socket_addrs()
            .map_err(|_| unreachable("DNS resolution"))?;
        let deadline = Instant::now() + self.timeout;
        let mut connected = None;
        let mut last_error = None;
        for address in addresses {
            if !self.access.allowed() {
                return Err(StreamError::Closed);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            match TcpStream::connect_timeout(&address, remaining) {
                Ok(stream) => {
                    connected = Some(stream);
                    break;
                }
                Err(error) => last_error = Some(error),
            }
        }
        let Some(mut stream) = connected else {
            return Err(match last_error {
                Some(error) if io_timeout(&error) || Instant::now() >= deadline => network_failure(
                    "TCP connection",
                    &std::io::Error::from(std::io::ErrorKind::TimedOut),
                ),
                _ => unreachable("TCP connection"),
            });
        };
        stream
            .set_read_timeout(Some(self.timeout))
            .map_err(|_| transport_failure("socket read configuration", false))?;
        stream
            .set_write_timeout(Some(self.timeout))
            .map_err(|_| transport_failure("socket write configuration", false))?;
        if via_proxy {
            if !self.access.allowed() {
                return Err(StreamError::Closed);
            }
            okilum_http::connect_tunnel(&mut stream, &host, port, crate::network::USER_AGENT)
                .map_err(|error| network_failure("proxy tunnel", &error))?;
        }
        let cancel = stream
            .try_clone()
            .map_err(|_| transport_failure("socket cancellation handle", false))?;
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        // subscribeShell includes the server directory before client-side project
        // filtering. Real servers can exceed tungstenite's 16 MiB frame default;
        // retain its 64 MiB message budget while admitting one unfragmented frame.
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_frame_size(Some(64 * 1024 * 1024));
        let (socket, _) =
            tungstenite::client_tls_with_config(url.as_str(), stream, Some(config), connector()?)
                .map_err(|error| match error {
                tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))
                    if response.status().as_u16() == 426 =>
                {
                    StreamError::IncompatibleProtocol
                }
                tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))
                    if response.status().as_u16() == 401 =>
                {
                    StreamError::PairingRequired
                }
                tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response)) => {
                    StreamError::Http(response.status().as_u16())
                }
                // Any TLS failure here is the certificate path in practice
                // (TLS inspection, an untrusted or mismatched certificate).
                tungstenite::HandshakeError::Failure(tungstenite::Error::Tls(_)) => {
                    let _ = transport_failure("TLS handshake", false);
                    StreamError::Network(NetworkCause::Certificate)
                }
                tungstenite::HandshakeError::Failure(tungstenite::Error::Io(error)) => {
                    network_failure("TLS/WebSocket upgrade", &error)
                }
                _ => transport_failure("WebSocket upgrade", false),
            })?;
        let phases = ConnectPhases {
            auth_done,
            websocket_open: Instant::now(),
        };
        Ok((socket, cancel, phases))
    }

    /// One explicit connection attempt. Every reconnect obtains a new ticket;
    /// neither a refused native session nor a network error starts OAuth.
    pub fn subscribe(
        &self,
        thread_id: &str,
        resume: Option<ResumeCursor>,
    ) -> StreamResult<ThreadSubscription> {
        self.subscribe_thread(thread_id, resume, None)
    }

    pub fn subscribe_linked_thread(
        &self,
        environment_id: &str,
        thread_id: &str,
    ) -> StreamResult<ThreadSubscription> {
        self.subscribe_thread(thread_id, None, Some(environment_id))
    }

    fn subscribe_thread(
        &self,
        thread_id: &str,
        resume: Option<ResumeCursor>,
        linked_environment: Option<&str>,
    ) -> StreamResult<ThreadSubscription> {
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        self.token.validate(&self.environment, crate::unix_now())?;
        if thread_id.trim().is_empty() {
            return Err(StreamError::Protocol("empty thread id"));
        }
        if resume.as_ref().is_some_and(|cursor| {
            cursor.origin != self.environment.origin() || cursor.thread_id != thread_id
        }) {
            return Err(StreamError::Protocol(
                "resume cursor belongs to another thread or server",
            ));
        }
        let (socket, cancel, phases) = self.open_socket()?;
        let mut subscription = ThreadSubscription {
            socket,
            cancel,
            phases,
            origin: self.environment.origin(),
            thread_id: thread_id.into(),
            cursor: resume,
            closed: false,
            access: self.access.clone(),
        };
        let (tag, payload) = if let Some(environment) = linked_environment {
            (
                "peerLinks.subscribeThread",
                json!({"environmentId":environment,"threadId":thread_id}),
            )
        } else {
            let mut payload = json!({"threadId":thread_id,"requestCompletionMarker":true,"acceptBoundedSnapshot":true});
            if let Some(cursor) = &subscription.cursor {
                payload["afterSequence"] = cursor.sequence.into();
            }
            ("orchestration.subscribeThread", payload)
        };
        subscription
            .send(json!({"_tag":"Request","id":"1","tag":tag,"payload":payload,"headers":[]}))?;
        Ok(subscription)
    }
}

/// T3 wraps the engine's receipt lookup error in the dispatch RPC error.
/// Effect encodes its cause as an Error's name and message. Match the receipt
/// error for the command we sent, since the outer failure can follow a commit.
fn is_rejected_command_receipt(exit: &Value, command_id: &str) -> bool {
    let Some([reason]) = exit["cause"].as_array().map(Vec::as_slice) else {
        return false;
    };
    let error = &reason["error"];
    let cause = &error["cause"];
    if exit["_tag"] != "Failure" || reason["_tag"] != "Fail" || command_id.is_empty() {
        return false;
    }
    let Some(message) = cause["message"].as_str() else {
        return false;
    };
    match (error["_tag"].as_str(), cause["name"].as_str()) {
        (
            Some("OrchestrationDispatchCommandError"),
            Some("OrchestrationCommandPreviouslyRejectedError"),
        ) => message.starts_with(&format!("Command previously rejected ({command_id}): ")),
        (
            Some("OrchestrationV2DispatchCommandError"),
            Some("OrchestratorCommandPreviouslyRejectedError"),
        ) => {
            error["commandId"] == command_id
                && message.starts_with(&format!("Command {command_id} was previously rejected: "))
        }
        _ => false,
    }
}

/// A cancellation handle can wake a blocked background receive immediately.
/// Cancellation does not dispatch `run.interrupt` or stop the remote agent.
pub struct CancelSubscription(TcpStream);

impl CancelSubscription {
    pub fn cancel(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

pub struct ThreadSubscription {
    access: crate::NetworkAccess,
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    cancel: TcpStream,
    phases: ConnectPhases,
    origin: String,
    thread_id: String,
    cursor: Option<ResumeCursor>,
    closed: bool,
}

impl ThreadSubscription {
    /// Connect-phase timestamps captured while this socket opened (#2518).
    pub fn phases(&self) -> ConnectPhases {
        self.phases
    }

    pub fn cancellation(&self) -> StreamResult<CancelSubscription> {
        self.cancel
            .try_clone()
            .map(CancelSubscription)
            .map_err(|_| StreamError::Unreachable)
    }

    pub fn cursor(&self) -> Option<ResumeCursor> {
        self.cursor.clone()
    }

    /// Receives one chunk, preserving event boundaries and unknown event
    /// payloads for the next slice's reducer. `apply` must atomically accept
    /// the whole batch (or retain its previous projection on error).
    ///
    /// A successful apply commits the cursor even if writing the ACK fails:
    /// that projection can resume safely. A rejected batch closes the socket
    /// without acknowledging or advancing it. No unbounded queue is allocated.
    pub fn receive(
        &mut self,
        apply: impl FnOnce(&[ThreadUpdate]) -> StreamResult<()>,
    ) -> StreamResult<()> {
        if self.closed {
            return Err(StreamError::Closed);
        }
        let result = self.receive_inner(apply);
        if result.is_err() {
            self.closed = true;
            let _ = self.cancel.shutdown(Shutdown::Both);
        }
        result
    }

    fn receive_inner(
        &mut self,
        apply: impl FnOnce(&[ThreadUpdate]) -> StreamResult<()>,
    ) -> StreamResult<()> {
        let value = self.read_chunk()?;
        let (updates, sequence) = protocol::decode_chunk(
            &value,
            &self.thread_id,
            self.cursor.as_ref().map(|cursor| cursor.sequence),
        )?;
        apply(&updates)?;
        self.cursor = sequence.map(|sequence| ResumeCursor {
            origin: self.origin.clone(),
            thread_id: self.thread_id.clone(),
            sequence,
        });
        self.send(json!({"_tag":"Ack","requestId":"1"}))
    }

    fn read_chunk(&mut self) -> StreamResult<Value> {
        // Effect RPC clients initiate keepalives (server replies with Pong).
        self.send(json!({"_tag":"Ping"}))?;
        let mut awaiting_pong = true;
        loop {
            let message = match self.socket.read() {
                Ok(message) => message,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) && !awaiting_pong =>
                {
                    self.send(json!({"_tag":"Ping"}))?;
                    awaiting_pong = true;
                    continue;
                }
                Err(_) => return Err(StreamError::Closed),
            };
            let value: Value = match message {
                Message::Text(text) => serde_json::from_str(&text)
                    .map_err(|_| StreamError::Protocol("invalid JSON"))?,
                Message::Ping(_) => {
                    self.socket.flush().map_err(|_| StreamError::Closed)?;
                    continue;
                }
                Message::Pong(_) => continue,
                Message::Close(_) => return Err(StreamError::Closed),
                _ => return Err(StreamError::Protocol("unsupported frame")),
            };
            match value["_tag"].as_str() {
                Some("Pong") => {
                    awaiting_pong = false;
                    continue;
                }
                Some("Ping") => {
                    self.send(json!({"_tag":"Pong"}))?;
                    continue;
                }
                Some("Exit") if value["requestId"] == "1" => {
                    return Err(if value["exit"]["_tag"] == "Success" {
                        StreamError::Closed
                    } else {
                        StreamError::Rejected
                    })
                }
                Some("Chunk") if value["requestId"] == "1" => {
                    return Ok(value);
                }
                _ => return Err(StreamError::Protocol("unexpected RPC response")),
            }
        }
    }

    fn send(&mut self, value: Value) -> StreamResult<()> {
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        self.socket
            .send(Message::Text(value.to_string().into()))
            .map_err(|_| StreamError::Closed)
    }

    /// Call off the UI thread; `cancellation().cancel()` is the immediate
    /// alternative when a background receiver owns this subscription.
    pub fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.send(json!({"_tag":"Interrupt","requestId":"1","interruptors":[]}));
            let _ = self.socket.close(None);
            let _ = self.cancel.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for ThreadSubscription {
    fn drop(&mut self) {
        // Ownership can end on the UI thread. Never flush protocol frames or
        // perform a close handshake here; graceful close is explicit. Closing
        // the TCP stream cancels the RPC without stopping the remote agent.
        let _ = self.cancel.shutdown(Shutdown::Both);
    }
}
