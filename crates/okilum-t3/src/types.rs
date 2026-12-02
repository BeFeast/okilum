//! The parts of T3's MCP results Okilum uses. Field names follow T3's
//! contracts (`packages/contracts/src/orchestratorMcp.ts`); fields Okilum
//! does not read are ignored, so a newer server stays readable.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerIdentity {
    pub environment_id: String,
    pub label: String,
}

/// The peer's label and reachability, as reported by the connected server.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkedEnvironment {
    #[serde(flatten)]
    pub identity: ServerIdentity,
    pub status: LinkStatus,
    pub last_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LinkStatus {
    Reachable,
    Unreachable,
    Expired,
}

impl ServerIdentity {
    pub fn thread_url(&self, thread_id: &str) -> String {
        // Upstream promptLinkAppPath accepts the threads host. Encode each ID
        // as a path segment; app/# is the renderer URL, not an external link.
        let mut url = url::Url::parse("t3code://threads/").unwrap();
        url.path_segments_mut()
            .unwrap()
            .pop_if_empty()
            .push(&self.environment_id)
            .push(thread_id);
        url.into()
    }
}

/// One question of a pending user-input request, as `t3_pending_request`
/// `read` returns it. Older servers may omit answer metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestion {
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub question: String,
    #[serde(default, deserialize_with = "optional_string")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "pending_options")]
    pub options: Vec<PendingOption>,
    #[serde(default)]
    pub allow_custom_answer: Option<bool>,
    #[serde(default, deserialize_with = "bool_or_false")]
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PendingOption {
    pub label: String,
    #[serde(default, deserialize_with = "optional_string")]
    pub value: Option<String>,
    #[serde(default, deserialize_with = "optional_string")]
    pub description: Option<String>,
}

fn optional_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(deserializer)?
        .as_str()
        .map(str::to_owned))
}

fn bool_or_false<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_bool().unwrap_or(false))
}

fn pending_options<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<PendingOption>, D::Error> {
    let raw = Value::deserialize(deserializer)?;
    Ok(raw
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| serde_json::from_value::<PendingOption>(value.clone()).ok())
        .filter(|option| !option.label.trim().is_empty())
        .collect())
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub title: String,
    pub workspace_root: String,
    pub default_model_selection: Option<ModelSelection>,
    pub archived_at: Option<String>,
    pub deleted_at: Option<String>,
    pub pinned_at: Option<String>,
    pub updated_at: Option<String>,
    pub tracked_folders: Option<Vec<TrackedFolder>>,
    /// The logo T3 found in the workspace, relative to `workspace_root`.
    #[serde(default)]
    pub favicon_path: Option<String>,
    /// The manual icon set in T3 or in Okilum (#1627). An unknown kind
    /// reads as none.
    #[serde(default, deserialize_with = "crate::projects::icon::lenient")]
    pub project_icon: Option<crate::projects::icon::ProjectIcon>,
    /// The repository T3 found at `workspace_root`: where its logo can be
    /// read on a machine without the checkout (#1627).
    #[serde(default, deserialize_with = "lenient_repository")]
    pub repository_identity: Option<RepositoryIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TrackedFolder {
    pub path: String,
}

/// The part of T3's `repositoryIdentity` Okilum reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryIdentity {
    pub display_name: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    /// `github`, `forgejo`, `gitea`, `gitlab`, … as T3 names the host.
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// A missing, null or unreadable identity is none: it never hides a project.
fn lenient_repository<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RepositoryIdentity>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// T3's canonical model selection: a provider instance, a model of that
/// instance, and option selections keyed by the catalog's descriptor ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    #[serde(
        default,
        deserialize_with = "deserialize_model_options",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub options: Vec<ModelOption>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub value: Value,
}

fn deserialize_model_options<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ModelOption>, D::Error> {
    let raw = Value::deserialize(deserializer)?;
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(_) => serde_json::from_value(raw).map_err(serde::de::Error::custom),
        Value::Object(map) => {
            let mut entries = std::collections::BTreeMap::new();
            for (raw_key, raw_value) in map {
                let id = raw_key.trim();
                if id.is_empty() {
                    continue;
                }
                let value = match raw_value {
                    Value::String(text) => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        Value::String(trimmed.to_owned())
                    }
                    Value::Bool(flag) => Value::Bool(flag),
                    _ => continue,
                };
                entries.insert(id.to_owned(), value);
            }
            Ok(entries
                .into_iter()
                .map(|(id, value)| ModelOption { id, value })
                .collect())
        }
        _ => Err(serde::de::Error::custom(
            "expected model options array, object map, or null",
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    pub thread_id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub status: String,
    pub latest_run_id: Option<String>,
    #[serde(default)]
    pub active_run_id: Option<String>,
    pub pending_request_count: Option<u64>,
    #[serde(default)]
    pub has_pending_user_input: bool,
    #[serde(default)]
    pub has_pending_approvals: bool,
    pub activity_run_status: Option<String>,
    pub pending_background_tasks: Option<Vec<crate::stream::shell::BackgroundTask>>,
    pub provider_instance_id: String,
    pub model: String,
    pub runtime_mode: String,
    pub linked_pull_request: Option<Value>,
    pub pull_requests: Option<Vec<Value>>,
    pub pinned: Option<bool>,
    #[serde(default)]
    pub settled: bool,
    pub settled_at: Option<String>,
    pub created_at: Option<String>,
    pub parent_thread_id: Option<String>,
    #[serde(default)]
    pub item_count: u64,
    pub updated_at: String,
}

impl ThreadSummary {
    pub fn pull_request_url(&self) -> Option<&str> {
        pull_request_url(self.linked_pull_request.as_ref())
    }

    /// Modern T3 lists all linked PRs; the legacy single link may be null.
    pub fn pull_request_urls(&self) -> Vec<&str> {
        let mut urls = Vec::new();
        for url in self.pull_request_url().into_iter().chain(
            self.pull_requests
                .iter()
                .flatten()
                .filter_map(|pr| pr.get("url")?.as_str()),
        ) {
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        urls
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDetail {
    pub thread_id: String,
    pub project_id: String,
    pub title: String,
    pub status: String,
    pub active_run_id: Option<String>,
    pub provider_instance_id: String,
    pub model: String,
    pub runtime_mode: String,
    pub linked_pull_request: Option<Value>,
    #[serde(default)]
    pub item_count: u64,
    #[serde(default)]
    pub pending_request_count: u64,
    pub updated_at: String,
}

impl ThreadDetail {
    pub fn pull_request_url(&self) -> Option<&str> {
        pull_request_url(self.linked_pull_request.as_ref())
    }
}

fn pull_request_url(linked: Option<&Value>) -> Option<&str> {
    linked?.get("url")?.as_str()
}

/// External PR actions accept ordinary web links without embedded credentials.
pub fn is_http_link(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

/// One timeline entry. An assistant message that is still streaming keeps
/// its `position` and grows; re-read it by `item_id` until `status` settles.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineItem {
    pub position: u64,
    pub item_id: String,
    pub run_id: Option<String>,
    pub message_id: Option<String>,
    pub created_by: Option<Value>,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    pub title: Option<String>,
    pub text: Option<String>,
    #[serde(default)]
    pub text_truncated: bool,
    pub next_text_offset: Option<u64>,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPage {
    pub thread: ThreadDetail,
    #[serde(default)]
    pub items: Vec<TimelineItem>,
    /// `None` when the page is empty: keep the last cursor you had.
    pub next_position: Option<u64>,
    #[serde(default)]
    pub has_more: bool,
}

/// Arguments of one `t3_thread_read` call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadQuery {
    pub thread_id: String,
    pub after_position: Option<u64>,
    pub item_id: Option<String>,
    pub text_offset: Option<u64>,
    pub limit: Option<u32>,
    pub max_chars_per_item: Option<u32>,
    /// Read from the first timeline item: T3's signed `afterPosition=-1`.
    /// Without a cursor, a thread-scoped T3 session reads newest first.
    pub from_start: bool,
}

impl ThreadQuery {
    pub fn messages(thread_id: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            ..Self::default()
        }
    }

    /// Oldest first, from the thread's first item.
    pub fn from_start(mut self) -> Self {
        self.from_start = true;
        self.after_position = None;
        self
    }

    pub fn after(mut self, position: u64) -> Self {
        self.after_position = Some(position);
        self
    }

    /// Re-read one item, from `text_offset` when its text was truncated.
    pub fn item(mut self, item_id: impl Into<String>, text_offset: Option<u64>) -> Self {
        self.item_id = Some(item_id.into());
        self.text_offset = text_offset;
        self
    }

    pub(crate) fn arguments(&self) -> Value {
        let mut args = json!({ "threadId": self.thread_id, "view": "messages" });
        let fields = [
            (
                "afterPosition",
                self.after_position
                    .map(Value::from)
                    .or(self.from_start.then(|| Value::from(-1i64))),
            ),
            ("itemId", self.item_id.clone().map(Value::from)),
            ("textOffset", self.text_offset.map(Value::from)),
            ("limit", self.limit.map(Value::from)),
            ("maxCharsPerItem", self.max_chars_per_item.map(Value::from)),
        ];
        for (name, value) in fields {
            if let Some(value) = value {
                args[name] = value;
            }
        }
        args
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    /// Waits behind the manager's active turn; the default for the remote.
    Queue,
    /// Starts at once, or steers a turn that can be steered.
    Auto,
}

impl SendMode {
    fn wire(self) -> &'static str {
        match self {
            SendMode::Queue => "queue",
            SendMode::Auto => "auto",
        }
    }
}

/// A message for a manager thread. The `client_request_id` is minted once,
/// with the message, and kept by the caller: re-sending the same value after
/// a dropped connection is how T3 knows not to deliver it twice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingMessage {
    pub thread_id: String,
    pub text: String,
    pub mode: SendMode,
    pub client_request_id: String,
}

impl OutgoingMessage {
    pub fn queue(thread_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            text: text.into(),
            mode: SendMode::Queue,
            client_request_id: format!("okilum-{}", uuid::Uuid::new_v4()),
        }
    }

    pub(crate) fn arguments(&self) -> Value {
        json!({
            "threadId": self.thread_id,
            "message": self.text,
            "mode": self.mode.wire(),
            "clientRequestId": self.client_request_id,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendReceipt {
    pub thread_id: String,
    pub message_id: String,
    pub run_id: String,
    pub status: String,
    /// `started`, `queued`, `steered` or `restarted`. Acceptance, not completion.
    pub delivery: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadConfiguration {
    pub thread_id: String,
    pub model_selection: ModelSelection,
    pub runtime_mode: String,
    pub interaction_mode: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// The ceiling of this client's credential.
    pub runtime_mode: String,
    #[serde(default)]
    pub providers: Vec<ProviderCapability>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapability {
    pub provider_instance_id: String,
    pub driver_kind: String,
    pub display_name: Option<String>,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub runtime_modes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub label: Option<String>,
    #[serde(default)]
    pub short_name: Option<String>,
    #[serde(default)]
    pub sub_provider: Option<String>,
    #[serde(default)]
    pub capabilities: Option<ModelCapabilities>,
}

impl ModelInfo {
    /// T3's supplied short name is presentation; the exact model id still
    /// belongs to every selection and mutation.
    pub fn display_name(&self) -> &str {
        self.short_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| self.label.as_deref().filter(|name| !name.trim().is_empty()))
            .unwrap_or(&self.id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default)]
    pub option_descriptors: Vec<ModelOptionDescriptor>,
}

/// Preserve the model's own ids, labels, typed choices and reported/default
/// values. Unknown future descriptor kinds are not synthesized as controls.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ModelOptionDescriptor {
    #[serde(rename_all = "camelCase")]
    Select {
        id: String,
        label: String,
        description: Option<String>,
        options: Vec<ModelOptionValue>,
        current_value: Option<String>,
        #[serde(default)]
        prompt_injected_values: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Boolean {
        id: String,
        label: String,
        description: Option<String>,
        current_value: Option<bool>,
    },
    #[serde(other)]
    Unsupported,
}

impl ModelOptionDescriptor {
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Select { id, .. } | Self::Boolean { id, .. } => Some(id),
            Self::Unsupported => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOptionValue {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    #[serde(default)]
    pub is_default: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retried_message_keeps_its_request_id() {
        let message = OutgoingMessage::queue("mcp:manager", "status?");
        let other = OutgoingMessage::queue("mcp:manager", "status?");
        assert_ne!(message.client_request_id, other.client_request_id);
        assert_eq!(message.arguments(), message.clone().arguments());
        assert_eq!(message.arguments()["mode"], "queue");
        assert!(message.client_request_id.len() <= 256);
    }

    #[test]
    fn a_query_sends_only_the_fields_it_sets() {
        let args = ThreadQuery::messages("t").after(7).arguments();
        assert_eq!(
            args,
            json!({ "threadId": "t", "view": "messages", "afterPosition": 7 })
        );
        let args = ThreadQuery::messages("t").from_start().arguments();
        assert_eq!(
            args,
            json!({ "threadId": "t", "view": "messages", "afterPosition": -1 })
        );
        let args = ThreadQuery::messages("t").item("i", Some(8000)).arguments();
        assert_eq!(args["itemId"], "i");
        assert_eq!(args["textOffset"], 8000);
        assert!(args.get("afterPosition").is_none());
    }

    #[test]
    fn model_selection_options_use_the_wire_shape() {
        let selection: ModelSelection = serde_json::from_value(json!({
            "instanceId": "claudeAgent",
            "model": "claude-opus-5-5",
            "options": [{ "id": "effort", "value": "medium" }]
        }))
        .unwrap();
        assert_eq!(selection.options[0].id, "effort");
        let bare = ModelSelection {
            instance_id: "codex".into(),
            model: "gpt-6-astra".into(),
            options: vec![],
        };
        assert_eq!(
            serde_json::to_value(&bare).unwrap(),
            json!({ "instanceId": "codex", "model": "gpt-6-astra" })
        );
    }

    #[test]
    fn model_selection_options_accept_object_map_null_and_reject_scalars() {
        let from_map: ModelSelection = serde_json::from_value(json!({
            "instanceId": "claudeAgent",
            "model": "claude-opus-5-5",
            "options": {
                "effort": " high ",
                "fastMode": false,
                "": "ignored",
                "blank": "   ",
                "unsupported": 42
            }
        }))
        .unwrap();
        let from_array: ModelSelection = serde_json::from_value(json!({
            "instanceId": "claudeAgent",
            "model": "claude-opus-5-5",
            "options": [
                { "id": "fastMode", "value": false },
                { "id": "effort", "value": "high" }
            ]
        }))
        .unwrap();
        assert!(crate::models::selections_match(&from_map, &from_array));
        assert_eq!(
            serde_json::to_value(&from_map).unwrap(),
            json!({
                "instanceId": "claudeAgent",
                "model": "claude-opus-5-5",
                "options": [
                    { "id": "effort", "value": "high" },
                    { "id": "fastMode", "value": false }
                ]
            })
        );

        let from_null: ModelSelection = serde_json::from_value(json!({
            "instanceId": "codex",
            "model": "gpt-6-astra",
            "options": null
        }))
        .unwrap();
        let omitted: ModelSelection = serde_json::from_value(json!({
            "instanceId": "codex",
            "model": "gpt-6-astra"
        }))
        .unwrap();
        assert_eq!(from_null, omitted);
        assert!(from_null.options.is_empty());
        assert_eq!(
            serde_json::to_value(&from_null).unwrap(),
            json!({ "instanceId": "codex", "model": "gpt-6-astra" })
        );

        for invalid in [
            json!("high"),
            json!(1),
            json!(true),
            json!([{ "id": "effort" }]),
        ] {
            assert!(
                serde_json::from_value::<ModelSelection>(json!({
                    "instanceId": "codex",
                    "model": "gpt-6-astra",
                    "options": invalid
                }))
                .is_err(),
                "non-contract options shape must fail closed"
            );
        }
    }
}

#[cfg(test)]
mod desktop_link_tests {
    use super::*;
    #[test]
    fn upstream_desktop_threads_route_preserves_thread_identity() {
        let identity = ServerIdentity {
            environment_id: "remote-env".into(),
            label: "remote".into(),
        };
        assert_eq!(
            identity.thread_url("mcp:launch:abc"),
            "t3code://threads/remote-env/mcp:launch:abc"
        );
        let url = url::Url::parse(&identity.thread_url("thread/with ?#% Ю")).unwrap();
        assert_eq!(url.scheme(), "t3code");
        assert_eq!(url.host_str(), Some("threads"));
        assert!(url.fragment().is_none());
        assert!(url.query().is_none());
        assert_eq!(url.path(), "/remote-env/thread%2Fwith%20%3F%23%25%20%D0%AE");
    }
}
