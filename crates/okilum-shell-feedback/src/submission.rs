//! What makes a retry recognizable as the same report (#4135): its private ID
//! and the parts the app would otherwise collect anew for every attempt.
use super::Metadata;
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use std::path::Path;
use uuid::Uuid;

/// Created with the draft and saved in it. The ID stays the same over retries,
/// restarts and edits. It is replaced only when the server says that the ID
/// can bring no receipt for this draft (`AttemptFailure::retires_report_id`).
#[derive(Clone, Serialize, Deserialize)]
pub struct Submission {
    id: Uuid,
    /// The log lines of the first attempt.
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub log: Option<LogSelection>,
    /// The system details of the first attempt.
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub meta: Option<Metadata>,
}

/// A bounded log region and its digest, never a second copy of the log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSelection {
    pub(super) end: u64,
    pub(super) limit: usize,
    pub(super) digest: [u8; 32],
}

impl Submission {
    #[allow(clippy::new_without_default, reason = "every call makes another ID")]
    pub fn new() -> Self {
        Self::with_id(Uuid::new_v4())
    }
    fn with_id(id: Uuid) -> Self {
        Self {
            id,
            log: None,
            meta: None,
        }
    }
    /// Older builds saved no ID, but named every draft folder with a random UUID.
    pub(super) fn of_older_draft(directory: &Path) -> Self {
        directory
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| oklabs_feedback_client::ReportId::parse(name).is_ok())
            .and_then(|name| name.parse().ok())
            .map_or_else(Self::new, Self::with_id)
    }
    pub fn report_id(&self) -> anyhow::Result<oklabs_feedback_client::ReportId> {
        oklabs_feedback_client::ReportId::parse(&self.id.to_string())
    }
}

/// Another build may save these fields differently. That must not make the
/// authored draft unreadable.
pub(super) fn optional<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}
