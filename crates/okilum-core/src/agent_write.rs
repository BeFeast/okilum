//! Agent-friendly S2: durable edit proposals and revision-checked direct source writes (#3963).
//!
//! Rules (Oleg, 2026-12-16, #166 comment 119414; `docs/ai-brain-contracts.md`):
//! - Agents write directly (`write_source`) only inside vault-relative folders the user explicitly
//!   selected in Settings → Agents (vault-level list, default empty). Everywhere else: `forbidden`
//!   with a hint to use `propose_edit`.
//! - `write_source` follows the `SourceWrite` contract: per-vault/path serialization, revision
//!   re-check under the serialization boundary, durable intent + recoverable preimage persisted
//!   before atomic replace via `okilum-safe-write` + `okilum-write-authority`, idempotent retry by
//!   `operation_id`, `conflict` with durable `conflict_id` on stale revision (never overwrite,
//!   never write conflict markers), and crash-between-replace-and-ack reconciliation.
//! - `propose_edit` stores proposals durably outside the vault and outside the deletable search
//!   index (under `<state_dir>/agent-writes/<vault_scope>/`), never touches the note, checks
//!   `expected_revision`, and is idempotent by `operation_id`.
//! - Accepting a proposal moves the pending ones of the same base revision to the new revision when
//!   their byte ranges provably do not meet it (`rebase`, #4261). All others keep the conflict.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::agent_source::bytes_revision;
use crate::vault;

mod rebase;

pub const SETTINGS_SCHEMA: &str = "okilum-agent-write/v1";
pub const PROPOSAL_SCHEMA: &str = "okilum-agent-proposal/v1";
pub const OPERATION_SCHEMA: &str = "okilum-agent-operation/v1";

/// Structured error codes for agent write and proposal operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentWriteErrorCode {
    Forbidden,
    Conflict,
    NotFound,
    InvalidPath,
    InvalidRequest,
    IoError,
    Indeterminate,
    /// The proposal is no longer the version that was shown. Nothing was written.
    ProposalChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWriteConflict {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_id: Option<String>,
    pub path: String,
    pub expected_revision: Option<String>,
    pub current_revision: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentWriteError {
    pub code: AgentWriteErrorCode,
    pub message: String,
    pub hint: Option<String>,
    pub conflict: Option<Box<AgentWriteConflict>>,
}

impl AgentWriteError {
    pub fn new(code: AgentWriteErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            conflict: None,
        }
    }

    pub fn forbidden(path: &str) -> Self {
        Self {
            code: AgentWriteErrorCode::Forbidden,
            message: format!(
                "direct agent write is not allowed for {path:?}: folder is not selected in Settings → Agents and T3"
            ),
            hint: Some(
                "Use propose_edit to submit a reviewable proposal, or add the folder in Okilum Settings → Agents and T3."
                    .to_owned(),
            ),
            conflict: None,
        }
    }

    pub fn conflict(conflict: AgentWriteConflict) -> Self {
        let message = conflict.reason.clone();
        Self {
            code: AgentWriteErrorCode::Conflict,
            message,
            hint: None,
            conflict: Some(Box::new(conflict)),
        }
    }

    pub fn code_str(&self) -> &'static str {
        match self.code {
            AgentWriteErrorCode::Forbidden => "forbidden",
            AgentWriteErrorCode::Conflict => "conflict",
            AgentWriteErrorCode::NotFound => "not_found",
            AgentWriteErrorCode::InvalidPath => "invalid_path",
            AgentWriteErrorCode::InvalidRequest => "invalid_request",
            AgentWriteErrorCode::IoError => "io_error",
            AgentWriteErrorCode::Indeterminate => "indeterminate",
            AgentWriteErrorCode::ProposalChanged => "proposal_changed",
        }
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert(
            "error".into(),
            serde_json::Value::String(self.code_str().into()),
        );
        map.insert(
            "message".into(),
            serde_json::Value::String(self.message.clone()),
        );
        if let Some(hint) = &self.hint {
            map.insert("hint".into(), serde_json::Value::String(hint.clone()));
        }
        if let Some(conflict) = &self.conflict {
            if let Some(id) = &conflict.conflict_id {
                map.insert("conflict_id".into(), serde_json::Value::String(id.clone()));
            }
            map.insert(
                "path".into(),
                serde_json::Value::String(conflict.path.clone()),
            );
            map.insert(
                "expected_revision".into(),
                conflict
                    .expected_revision
                    .clone()
                    .map(serde_json::Value::String)
                    .unwrap_or(serde_json::Value::Null),
            );
            map.insert(
                "current_revision".into(),
                conflict
                    .current_revision
                    .clone()
                    .map(serde_json::Value::String)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        serde_json::Value::Object(map)
    }
}

impl std::fmt::Display for AgentWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code_str(), self.message)
    }
}

impl std::error::Error for AgentWriteError {}

impl From<std::io::Error> for AgentWriteError {
    fn from(err: std::io::Error) -> Self {
        Self::new(AgentWriteErrorCode::IoError, err.to_string())
    }
}

/// A single byte-range edit `[start, end)` over exact source bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRangeEdit {
    pub byte_range: [usize; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_base64: Option<String>,
}

fn default_context_token_budget() -> u32 {
    crate::agent_context::DEFAULT_TOKEN_BUDGET
}

/// Vault-level Settings → Agents configuration (default: empty).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWriteSettings {
    pub schema: String,
    #[serde(default)]
    pub allowed_folders: Vec<String>,
    #[serde(default = "default_context_token_budget")]
    pub context_token_budget: u32,
}

impl Default for AgentWriteSettings {
    fn default() -> Self {
        Self {
            schema: SETTINGS_SCHEMA.to_owned(),
            allowed_folders: Vec::new(),
            context_token_budget: default_context_token_budget(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOutcome {
    Written,
    Unchanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWriteRequest {
    pub path: String,
    pub expected_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<ByteRangeEdit>>,
    pub operation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWriteReceipt {
    pub operation_id: String,
    pub path: String,
    pub previous_revision: Option<String>,
    pub revision: String,
    pub outcome: WriteOutcome,
}

/// Durable operation journal record for `write_source`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationRecord {
    pub schema: String,
    pub request: AgentWriteRequest,
    pub preimage_base64: Option<String>,
    pub previous_revision: Option<String>,
    pub proposed_base64: Option<String>,
    pub wanted_revision: Option<String>,
    pub receipt: Option<AgentWriteReceipt>,
    pub conflict: Option<AgentWriteConflict>,
    #[serde(default)]
    pub divergent_observations_base64: Vec<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Pending,
    Accepted,
    Rejected,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeEditRequest {
    pub path: String,
    pub expected_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<ByteRangeEdit>>,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProposal {
    pub schema: String,
    pub proposal_id: String,
    pub operation_id: String,
    pub path: String,
    pub expected_revision: Option<String>,
    pub proposed_base64: String,
    pub proposed_revision: String,
    pub rationale: String,
    #[serde(default)]
    pub sources: Vec<String>,
    pub status: ProposalStatus,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resulting_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_current_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_digest: Option<String>,
    /// The edits behind `proposed_base64`, as ranges of the `expected_revision` bytes. Absent for
    /// whole-content proposals and those stored before #4261; such a proposal is never moved to
    /// another revision. `proposed_base64` always stays the complete note for `expected_revision`,
    /// so a build that ignores this field still accepts or refuses the proposal correctly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<ByteRangeEdit>>,
}

/// The version of a proposal that the user saw. Accept needs it, because a pending proposal can
/// move to another revision while its diff is on screen. Only `AgentProposal::shown_on` makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownProposal {
    proposal_id: String,
    expected_revision: Option<String>,
    proposed_revision: String,
}

impl ShownProposal {
    pub fn proposal_id(&self) -> &str {
        &self.proposal_id
    }
}

impl AgentProposal {
    /// The version shown by a diff from exactly the bytes `note` (`None`: no such file). There is
    /// none when the proposal is for other bytes: that diff is not what Accept would write.
    pub fn shown_on(&self, note: Option<&[u8]>) -> Option<ShownProposal> {
        (note.map(bytes_revision) == self.expected_revision).then(|| self.shown())
    }

    fn shown(&self) -> ShownProposal {
        ShownProposal {
            proposal_id: self.proposal_id.clone(),
            expected_revision: self.expected_revision.clone(),
            proposed_revision: self.proposed_revision.clone(),
        }
    }

    /// Decode proposed bytes as UTF-8 text when valid UTF-8.
    pub fn proposed_text(&self) -> Option<String> {
        let bytes = STANDARD.decode(&self.proposed_base64).ok()?;
        String::from_utf8(bytes).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProposalSummary {
    pub proposal_id: String,
    pub operation_id: String,
    pub path: String,
    pub expected_revision: Option<String>,
    pub proposed_revision: String,
    pub rationale: String,
    pub sources: Vec<String>,
    pub status: ProposalStatus,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resulting_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_current_revision: Option<String>,
}

impl From<&AgentProposal> for AgentProposalSummary {
    fn from(p: &AgentProposal) -> Self {
        Self {
            proposal_id: p.proposal_id.clone(),
            operation_id: p.operation_id.clone(),
            path: p.path.clone(),
            expected_revision: p.expected_revision.clone(),
            proposed_revision: p.proposed_revision.clone(),
            rationale: p.rationale.clone(),
            sources: p.sources.clone(),
            status: p.status,
            created_at: p.created_at.clone(),
            resolved_at: p.resolved_at.clone(),
            resulting_revision: p.resulting_revision.clone(),
            conflict_current_revision: p.conflict_current_revision.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeEditResult {
    pub proposal_id: String,
    pub operation_id: String,
    pub path: String,
    pub expected_revision: Option<String>,
    pub proposed_revision: String,
    pub status: ProposalStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptProposalResult {
    pub proposal: AgentProposal,
    pub previous_revision: Option<String>,
    pub revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum CommitPoint {
    AfterReplaceBeforeAck,
    AckedBeforeRebase,
    OneRebased,
}

/// Resolve the default durable application state directory (shared by `okilum-shell` and `okilum-cored`).
pub fn default_state_dir() -> Result<PathBuf, AgentWriteError> {
    if let Some(dir) = std::env::var_os("OKILUM_STATE_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(dir);
    }
    #[cfg(target_os = "macos")]
    let dir = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support/com.befeast.okilum"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|base| base.join("okilum"))
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state/okilum"))
        });
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("okilum"));
    dir.filter(|p| p.is_absolute()).ok_or_else(|| {
        AgentWriteError::new(
            AgentWriteErrorCode::IoError,
            "no absolute Okilum state directory is available",
        )
    })
}

/// Deterministic scope key matching `okilum-write-authority` and `scripts/verify.py` (`{vault_scope}`).
pub fn vault_scope_key(vault_root: &Path) -> Result<String, AgentWriteError> {
    let canonical = fs::canonicalize(vault_root).map_err(|err| {
        AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            format!("cannot resolve vault root {}: {err}", vault_root.display()),
        )
    })?;
    Ok(format!(
        "{:x}",
        Sha256::digest(canonical.as_os_str().as_encoded_bytes())
    ))
}

pub fn validate_vault_relative_path(path: &str) -> Result<(), AgentWriteError> {
    if path.is_empty() || path.contains('\\') || path.starts_with('/') {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            format!("path must be vault-relative: {path:?}"),
        ));
    }
    let rel = Path::new(path);
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            format!("path escapes or is not normalized: {path:?}"),
        ));
    }
    if vault::service_path(rel) {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            format!("service paths cannot be targeted by agent writes: {path:?}"),
        ));
    }
    Ok(())
}

/// Normalize a vault-relative folder path for Settings → Agents.
/// Rejects empty, root, escapes (`..`), backslashes, and service paths.
pub fn normalize_allowed_folder(folder: &str) -> Result<String, AgentWriteError> {
    let trimmed = folder.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            "folder path cannot be empty or vault root",
        ));
    }
    validate_vault_relative_path(trimmed)?;
    let normalized = Path::new(trimmed)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    Ok(normalized)
}

fn validate_revision(rev: &str) -> Result<(), AgentWriteError> {
    if rev.len() != 71
        || !rev.starts_with("sha256:")
        || !rev[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            format!("invalid sha256 revision: {rev:?}"),
        ));
    }
    Ok(())
}

fn validate_id(id: &str, label: &str) -> Result<(), AgentWriteError> {
    if id.is_empty()
        || id.len() > 128
        || id == "."
        || id == ".."
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            format!("invalid {label}: {id:?}"),
        ));
    }
    Ok(())
}

fn replacement_bytes(edit: &ByteRangeEdit) -> Result<Vec<u8>, AgentWriteError> {
    match (&edit.replacement, &edit.replacement_base64) {
        (Some(text), None) => Ok(text.as_bytes().to_vec()),
        (None, Some(b64)) => STANDARD.decode(b64).map_err(|err| {
            AgentWriteError::new(
                AgentWriteErrorCode::InvalidRequest,
                format!("invalid replacement_base64: {err}"),
            )
        }),
        _ => Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            "each edit must provide exactly one of `replacement` or `replacement_base64`",
        )),
    }
}

/// Apply either `content_base64` or non-overlapping `edits` to `current` bytes.
pub fn resolve_proposed_bytes(
    current: Option<&[u8]>,
    content_base64: Option<&str>,
    edits: Option<&[ByteRangeEdit]>,
) -> Result<Vec<u8>, AgentWriteError> {
    match (content_base64, edits) {
        (Some(b64), None) => STANDARD.decode(b64).map_err(|err| {
            AgentWriteError::new(
                AgentWriteErrorCode::InvalidRequest,
                format!("invalid content_base64: {err}"),
            )
        }),
        (None, Some(edits)) => {
            let base = current.unwrap_or(&[]);
            let base_utf8 = std::str::from_utf8(base).ok();
            let mut normalized: Vec<(usize, usize, Vec<u8>)> = Vec::with_capacity(edits.len());
            for edit in edits {
                let [start, end] = edit.byte_range;
                if start > end || end > base.len() {
                    return Err(AgentWriteError::new(
                        AgentWriteErrorCode::InvalidRequest,
                        format!(
                            "edit byte_range [{start}, {end}) out of bounds for {} bytes",
                            base.len()
                        ),
                    ));
                }
                if let Some(base_str) = base_utf8 {
                    if !base_str.is_char_boundary(start) || !base_str.is_char_boundary(end) {
                        return Err(AgentWriteError::new(
                            AgentWriteErrorCode::InvalidRequest,
                            format!(
                                "edit byte_range [{start}, {end}) splits a UTF-8 character boundary"
                            ),
                        ));
                    }
                }
                let replacement_bytes = replacement_bytes(edit)?;
                normalized.push((start, end, replacement_bytes));
            }
            normalized.sort_by_key(|(start, end, _)| (*start, *end));
            for pair in normalized.windows(2) {
                if pair[0].1 > pair[1].0 {
                    return Err(AgentWriteError::new(
                        AgentWriteErrorCode::InvalidRequest,
                        format!(
                            "overlapping edit byte ranges: [{}, {}) and [{}, {})",
                            pair[0].0, pair[0].1, pair[1].0, pair[1].1
                        ),
                    ));
                }
            }
            let mut out = Vec::with_capacity(base.len());
            let mut cursor = 0usize;
            for (start, end, repl) in normalized {
                out.extend_from_slice(&base[cursor..start]);
                out.extend_from_slice(&repl);
                cursor = end;
            }
            out.extend_from_slice(&base[cursor..]);
            if base_utf8.is_some() && std::str::from_utf8(&out).is_err() {
                return Err(AgentWriteError::new(
                    AgentWriteErrorCode::InvalidRequest,
                    "edits would produce invalid UTF-8 from a valid UTF-8 note",
                ));
            }
            Ok(out)
        }
        (Some(_), Some(_)) => Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            "provide either `content_base64` or `edits`, not both",
        )),
        (None, None) => Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            "either `content_base64` or `edits` is required",
        )),
    }
}

fn validate_write_request(request: &AgentWriteRequest) -> Result<(), AgentWriteError> {
    validate_id(&request.operation_id, "operation_id")?;
    validate_vault_relative_path(&request.path)?;
    if let Some(rev) = &request.expected_revision {
        validate_revision(rev)?;
    }
    if request.content_base64.is_some() == request.edits.is_some() {
        return Err(AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            "provide exactly one of `content_base64` or `edits`",
        ));
    }
    Ok(())
}

struct VaultLock {
    #[cfg_attr(windows, allow(dead_code))]
    file: File,
    #[cfg(unix)]
    owner_pid: u32,
}

impl VaultLock {
    fn acquire(path: &Path) -> Result<Self, AgentWriteError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
            loop {
                match rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive) {
                    Ok(()) => break,
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(err) => {
                        return Err(AgentWriteError::new(
                            AgentWriteErrorCode::IoError,
                            format!("lock {}: {err}", path.display()),
                        ));
                    }
                }
            }
            Ok(Self {
                file,
                owner_pid: std::process::id(),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(path)?;
            Ok(Self { file })
        }
    }
}

impl Drop for VaultLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.owner_pid == std::process::id() {
            let _ = rustix::fs::flock(&self.file, rustix::fs::FlockOperation::Unlock);
        }
    }
}

/// Durable per-vault store for Settings → Agents, proposals, and revision-checked `write_source`.
#[derive(Clone, Debug)]
pub struct AgentWriteStore {
    vault_root: PathBuf,
    scope_dir: PathBuf,
}

impl AgentWriteStore {
    /// Open a vault's agent-write store under `state_root` (or `default_state_dir()`).
    /// Fails if `state_root` overlaps `vault_root` (operational data must stay outside the vault).
    pub fn open(vault_root: &Path, state_root: Option<&Path>) -> Result<Self, AgentWriteError> {
        let state_root = match state_root {
            Some(dir) => dir.to_path_buf(),
            None => default_state_dir()?,
        };
        if !state_root.is_absolute() {
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidPath,
                format!("state directory must be absolute: {}", state_root.display()),
            ));
        }
        let canonical_vault = fs::canonicalize(vault_root).map_err(|err| {
            AgentWriteError::new(
                AgentWriteErrorCode::InvalidPath,
                format!("cannot resolve vault root {}: {err}", vault_root.display()),
            )
        })?;
        fs::create_dir_all(&state_root)?;
        let canonical_state = fs::canonicalize(&state_root)?;
        if canonical_state.starts_with(&canonical_vault)
            || canonical_vault.starts_with(&canonical_state)
        {
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidPath,
                "agent write state directory must be separate from the vault",
            ));
        }
        let scope_key = format!(
            "{:x}",
            Sha256::digest(canonical_vault.as_os_str().as_encoded_bytes())
        );
        let scope_dir = canonical_state.join("agent-writes").join(scope_key);
        Ok(Self {
            vault_root: canonical_vault,
            scope_dir,
        })
    }

    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    pub fn scope_dir(&self) -> &Path {
        &self.scope_dir
    }

    fn settings_path(&self) -> PathBuf {
        self.scope_dir.join("settings.json")
    }

    fn proposals_dir(&self) -> PathBuf {
        self.scope_dir.join("proposals")
    }

    fn operations_dir(&self) -> PathBuf {
        self.scope_dir.join("operations")
    }

    fn lock_path(&self) -> PathBuf {
        self.scope_dir.join("writer.lock")
    }

    fn lock(&self) -> Result<VaultLock, AgentWriteError> {
        VaultLock::acquire(&self.lock_path())
    }

    fn persist_json<T: Serialize>(&self, path: &Path, value: &T) -> Result<(), AgentWriteError> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|err| {
            AgentWriteError::new(
                AgentWriteErrorCode::IoError,
                format!("serialize json: {err}"),
            )
        })?;
        let parent = path.parent().ok_or_else(|| {
            AgentWriteError::new(AgentWriteErrorCode::IoError, "missing parent directory")
        })?;
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist(path)
                .map_err(|e| AgentWriteError::from(e.error))?;
            File::open(parent)?.sync_all()?;
            Ok(())
        }
        #[cfg(windows)]
        {
            crate::source_state::persist(path, &bytes)
                .map_err(|err| AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string()))
        }
    }

    /// Load vault-level Settings → Agents. Missing file means default empty list.
    pub fn load_settings(&self) -> Result<AgentWriteSettings, AgentWriteError> {
        match fs::read(self.settings_path()) {
            Ok(bytes) => {
                let mut settings: AgentWriteSettings =
                    serde_json::from_slice(&bytes).map_err(|err| {
                        AgentWriteError::new(
                            AgentWriteErrorCode::IoError,
                            format!("invalid agent write settings: {err}"),
                        )
                    })?;
                let mut clean = BTreeSet::new();
                for folder in settings.allowed_folders.drain(..) {
                    if let Ok(norm) = normalize_allowed_folder(&folder) {
                        clean.insert(norm);
                    }
                }
                settings.allowed_folders = clean.into_iter().collect();
                Ok(settings)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(AgentWriteSettings::default())
            }
            Err(err) => Err(err.into()),
        }
    }

    pub fn save_settings(&self, settings: &AgentWriteSettings) -> Result<(), AgentWriteError> {
        let _lock = self.lock()?;
        let mut clean = BTreeSet::new();
        for folder in &settings.allowed_folders {
            clean.insert(normalize_allowed_folder(folder)?);
        }
        let normalized = AgentWriteSettings {
            schema: SETTINGS_SCHEMA.to_owned(),
            allowed_folders: clean.into_iter().collect(),
            context_token_budget: settings.context_token_budget,
        };
        self.persist_json(&self.settings_path(), &normalized)
    }

    pub fn add_allowed_folder(&self, folder: &str) -> Result<AgentWriteSettings, AgentWriteError> {
        let norm = normalize_allowed_folder(folder)?;
        let _lock = self.lock()?;
        let mut settings = self.load_settings()?;
        if !settings.allowed_folders.contains(&norm) {
            settings.allowed_folders.push(norm);
            settings.allowed_folders.sort();
        }
        self.persist_json(&self.settings_path(), &settings)?;
        Ok(settings)
    }

    pub fn remove_allowed_folder(
        &self,
        folder: &str,
    ) -> Result<AgentWriteSettings, AgentWriteError> {
        let norm = normalize_allowed_folder(folder)?;
        let _lock = self.lock()?;
        let mut settings = self.load_settings()?;
        settings.allowed_folders.retain(|f| f != &norm);
        self.persist_json(&self.settings_path(), &settings)?;
        Ok(settings)
    }

    /// True only when `rel_path` is strictly inside one of the user-selected folders.
    pub fn is_path_allowed(&self, rel_path: &str) -> Result<bool, AgentWriteError> {
        validate_vault_relative_path(rel_path)?;
        let settings = self.load_settings()?;
        Ok(path_matches_allowed_folders(
            rel_path,
            &settings.allowed_folders,
        ))
    }

    /// List existing non-hidden vault-relative folders for the Settings → Agents folder picker.
    pub fn list_vault_folders(&self) -> Vec<String> {
        let mut folders = BTreeSet::new();
        for entry in walkdir::WalkDir::new(&self.vault_root)
            .min_depth(1)
            .max_depth(4)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if !e.file_type().is_dir() {
                    return false;
                }
                let name = e.file_name().to_string_lossy();
                !name.starts_with('.')
            })
            .flatten()
        {
            if let Ok(rel) = entry.path().strip_prefix(&self.vault_root) {
                if !vault::service_path(rel) {
                    let s = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    if !s.is_empty() {
                        folders.insert(s);
                    }
                }
            }
        }
        folders.into_iter().collect()
    }

    /// Lightweight fingerprint of the proposals directory so the UI can detect new proposals cheaply.
    pub fn proposals_fingerprint(&self) -> Vec<(String, u64, u128)> {
        let dir = self.proposals_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                out.push((
                    entry.file_name().to_string_lossy().into_owned(),
                    meta.len(),
                    modified,
                ));
            }
        }
        out.sort();
        out
    }

    fn load_operation(
        &self,
        operation_id: &str,
    ) -> Result<Option<OperationRecord>, AgentWriteError> {
        let path = self.operations_dir().join(format!("{operation_id}.json"));
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| {
                AgentWriteError::new(
                    AgentWriteErrorCode::Indeterminate,
                    format!("invalid operation journal for {operation_id}; preserve for recovery"),
                )
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn save_operation(&self, record: &OperationRecord) -> Result<(), AgentWriteError> {
        let path = self
            .operations_dir()
            .join(format!("{}.json", record.request.operation_id));
        self.persist_json(&path, record)
    }

    /// Reconcile any other pending (unacknowledged) operation on `rel_path` against the actual
    /// bytes on disk so an interrupted write never permanently deadlocks the path.
    /// Preimage and proposed bytes remain durably preserved on the finalized record.
    fn reconcile_other_pending_operations(
        &self,
        rel_path: &str,
        current_op_id: &str,
        current: Option<&[u8]>,
        current_revision: Option<&str>,
    ) -> Result<(), AgentWriteError> {
        let dir = self.operations_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem == current_op_id {
                continue;
            }
            let Some(mut rec) = self.load_operation(stem)? else {
                continue;
            };
            if rec.receipt.is_some() || rec.conflict.is_some() || rec.request.path != rel_path {
                continue;
            }
            if current_revision.is_some() && current_revision == rec.wanted_revision.as_deref() {
                sync_parent_dir(&self.vault_root, rel_path)?;
                let wanted = rec
                    .wanted_revision
                    .clone()
                    .unwrap_or_else(|| current_revision.unwrap_or_default().to_owned());
                rec.receipt = Some(AgentWriteReceipt {
                    operation_id: rec.request.operation_id.clone(),
                    path: rec.request.path.clone(),
                    previous_revision: rec.previous_revision.clone(),
                    revision: wanted,
                    outcome: if rec.previous_revision.as_deref() == current_revision {
                        WriteOutcome::Unchanged
                    } else {
                        WriteOutcome::Written
                    },
                });
                self.save_operation(&rec)?;
            } else {
                if current_revision != rec.previous_revision.as_deref() {
                    rec.divergent_observations_base64
                        .push(current.map(|b| STANDARD.encode(b)));
                }
                let reason = if current_revision != rec.previous_revision.as_deref() {
                    "interrupted operation superseded by external edit; preimage preserved"
                } else {
                    "interrupted pre-replace intent superseded by newer operation; preimage preserved"
                };
                rec.conflict = Some(AgentWriteConflict {
                    conflict_id: Some(rec.request.operation_id.clone()),
                    path: rec.request.path.clone(),
                    expected_revision: rec.request.expected_revision.clone(),
                    current_revision: current_revision.map(str::to_owned),
                    reason: reason.to_owned(),
                });
                self.save_operation(&rec)?;
            }
        }
        Ok(())
    }

    /// Read exact bytes of `rel_path` without following symlinks outside the vault.
    /// Returns `Ok(None)` if the file (or a parent directory) does not exist.
    pub fn read_exact_bytes_optional(
        &self,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, AgentWriteError> {
        validate_vault_relative_path(rel_path)?;
        read_vault_file_safe(&self.vault_root, rel_path)
    }

    /// Direct revision-checked source write (`write_source`) into a user-selected folder.
    pub fn write_source(
        &self,
        request: AgentWriteRequest,
    ) -> Result<AgentWriteReceipt, AgentWriteError> {
        self.write_source_inner(request, true, None)
    }

    #[cfg(test)]
    pub(crate) fn write_source_with_hook(
        &self,
        request: AgentWriteRequest,
        hook: impl FnMut(CommitPoint) -> Result<(), AgentWriteError>,
    ) -> Result<AgentWriteReceipt, AgentWriteError> {
        let mut hook = hook;
        self.write_source_inner(request, true, Some(&mut hook))
    }

    fn write_source_inner(
        &self,
        request: AgentWriteRequest,
        enforce_allowlist: bool,
        hook: Option<&mut dyn FnMut(CommitPoint) -> Result<(), AgentWriteError>>,
    ) -> Result<AgentWriteReceipt, AgentWriteError> {
        validate_write_request(&request)?;
        let _lock = self.lock()?;
        self.write_source_locked(request, enforce_allowlist, hook)
    }

    /// The body of `write_source`. The caller holds this store's lock.
    fn write_source_locked(
        &self,
        request: AgentWriteRequest,
        enforce_allowlist: bool,
        mut hook: Option<&mut dyn FnMut(CommitPoint) -> Result<(), AgentWriteError>>,
    ) -> Result<AgentWriteReceipt, AgentWriteError> {
        validate_write_request(&request)?;
        let _authority = okilum_write_authority::operation(&self.vault_root).map_err(|err| {
            AgentWriteError::new(
                AgentWriteErrorCode::Indeterminate,
                format!("local writer authority unavailable: {err}"),
            )
        })?;

        let prior = self.load_operation(&request.operation_id)?;
        if let Some(prior) = &prior {
            if prior.request != request {
                return Err(AgentWriteError::new(
                    AgentWriteErrorCode::InvalidRequest,
                    "operation_id reused with different request parameters",
                ));
            }
            if let Some(receipt) = &prior.receipt {
                return Ok(receipt.clone());
            }
            if let Some(conflict) = &prior.conflict {
                return Err(AgentWriteError::conflict(conflict.clone()));
            }
        }

        if enforce_allowlist && !self.is_path_allowed(&request.path)? {
            if let Some(mut pending) = prior {
                let current = read_vault_file_safe(&self.vault_root, &request.path)?;
                let current_revision = current.as_deref().map(bytes_revision);
                pending.conflict = Some(AgentWriteConflict {
                    conflict_id: Some(pending.request.operation_id.clone()),
                    path: pending.request.path.clone(),
                    expected_revision: pending.request.expected_revision.clone(),
                    current_revision,
                    reason:
                        "folder removed from Settings -> Agents and T3 before interrupted write completed"
                            .to_owned(),
                });
                self.save_operation(&pending)?;
            }
            return Err(AgentWriteError::forbidden(&request.path));
        }

        let current = read_vault_file_safe(&self.vault_root, &request.path)?;
        let current_revision = current.as_deref().map(bytes_revision);
        self.reconcile_other_pending_operations(
            &request.path,
            &request.operation_id,
            current.as_deref(),
            current_revision.as_deref(),
        )?;

        let (mut record, proposed_bytes, wanted_revision) = if let Some(mut prior) = prior {
            let proposed_b64 = prior.proposed_base64.clone().ok_or_else(|| {
                AgentWriteError::new(
                    AgentWriteErrorCode::Indeterminate,
                    "pending operation missing proposed bytes",
                )
            })?;
            let proposed = STANDARD.decode(&proposed_b64).map_err(|_| {
                AgentWriteError::new(
                    AgentWriteErrorCode::Indeterminate,
                    "pending operation has invalid proposed bytes",
                )
            })?;
            let wanted = prior
                .wanted_revision
                .clone()
                .unwrap_or_else(|| bytes_revision(&proposed));

            // Crash-between-replace-and-ack reconciliation:
            if current_revision.as_deref() == Some(wanted.as_str()) {
                sync_parent_dir(&self.vault_root, &request.path)?;
                let receipt = AgentWriteReceipt {
                    operation_id: prior.request.operation_id.clone(),
                    path: prior.request.path.clone(),
                    previous_revision: prior.previous_revision.clone(),
                    revision: wanted,
                    outcome: if prior.previous_revision.as_deref() == current_revision.as_deref() {
                        WriteOutcome::Unchanged
                    } else {
                        WriteOutcome::Written
                    },
                };
                prior.receipt = Some(receipt.clone());
                self.save_operation(&prior).map_err(|e| {
                    AgentWriteError::new(AgentWriteErrorCode::Indeterminate, e.message)
                })?;
                return Ok(receipt);
            }
            if current_revision != prior.previous_revision {
                prior
                    .divergent_observations_base64
                    .push(current.as_deref().map(|b| STANDARD.encode(b)));
                let conflict = AgentWriteConflict {
                    conflict_id: Some(prior.request.operation_id.clone()),
                    path: prior.request.path.clone(),
                    expected_revision: prior.request.expected_revision.clone(),
                    current_revision: current_revision.clone(),
                    reason: "interrupted operation diverged on disk; closed as conflict with preimage preserved".to_owned(),
                };
                prior.conflict = Some(conflict.clone());
                self.save_operation(&prior).map_err(|e| {
                    AgentWriteError::new(AgentWriteErrorCode::Indeterminate, e.message)
                })?;
                return Err(AgentWriteError::conflict(conflict));
            }
            (prior, proposed, wanted)
        } else {
            // Revision check before computing edits so stale edits report conflict cleanly.
            if current_revision != request.expected_revision {
                let proposed_opt = resolve_proposed_bytes(
                    current.as_deref(),
                    request.content_base64.as_deref(),
                    request.edits.as_deref(),
                )
                .ok();
                let conflict = AgentWriteConflict {
                    conflict_id: Some(request.operation_id.clone()),
                    path: request.path.clone(),
                    expected_revision: request.expected_revision.clone(),
                    current_revision: current_revision.clone(),
                    reason: format!(
                        "revision mismatch for {}: expected {:?}, current {:?}",
                        request.path, request.expected_revision, current_revision
                    ),
                };
                let record = OperationRecord {
                    schema: OPERATION_SCHEMA.to_owned(),
                    request: request.clone(),
                    preimage_base64: current.as_deref().map(|b| STANDARD.encode(b)),
                    previous_revision: current_revision,
                    proposed_base64: proposed_opt.as_deref().map(|b| STANDARD.encode(b)),
                    wanted_revision: proposed_opt.as_deref().map(bytes_revision),
                    receipt: None,
                    conflict: Some(conflict.clone()),
                    divergent_observations_base64: Vec::new(),
                };
                self.save_operation(&record)?;
                return Err(AgentWriteError::conflict(conflict));
            }

            let proposed = resolve_proposed_bytes(
                current.as_deref(),
                request.content_base64.as_deref(),
                request.edits.as_deref(),
            )?;
            let wanted = bytes_revision(&proposed);

            if current_revision.as_deref() == Some(wanted.as_str()) {
                let receipt = AgentWriteReceipt {
                    operation_id: request.operation_id.clone(),
                    path: request.path.clone(),
                    previous_revision: current_revision.clone(),
                    revision: wanted.clone(),
                    outcome: WriteOutcome::Unchanged,
                };
                let record = OperationRecord {
                    schema: OPERATION_SCHEMA.to_owned(),
                    request: request.clone(),
                    preimage_base64: current.as_deref().map(|b| STANDARD.encode(b)),
                    previous_revision: current_revision,
                    proposed_base64: Some(STANDARD.encode(&proposed)),
                    wanted_revision: Some(wanted),
                    receipt: Some(receipt.clone()),
                    conflict: None,
                    divergent_observations_base64: Vec::new(),
                };
                self.save_operation(&record)?;
                return Ok(receipt);
            }

            // Persist durable intent + recoverable preimage BEFORE replacing the file.
            let record = OperationRecord {
                schema: OPERATION_SCHEMA.to_owned(),
                request: request.clone(),
                preimage_base64: current.as_deref().map(|b| STANDARD.encode(b)),
                previous_revision: current_revision.clone(),
                proposed_base64: Some(STANDARD.encode(&proposed)),
                wanted_revision: Some(wanted.clone()),
                receipt: None,
                conflict: None,
                divergent_observations_base64: Vec::new(),
            };
            self.save_operation(&record)?;
            (record, proposed, wanted)
        };

        // Atomic file creation or replacement via okilum-safe-write.
        match atomic_write_vault_file(
            &self.vault_root,
            &request.path,
            current.as_deref(),
            &proposed_bytes,
        )? {
            AtomicWriteOutcome::Written => {}
            AtomicWriteOutcome::ConcurrentConflict => {
                let latest = read_vault_file_safe(&self.vault_root, &request.path)?;
                let latest_rev = latest.as_deref().map(bytes_revision);
                let conflict = AgentWriteConflict {
                    conflict_id: Some(request.operation_id.clone()),
                    path: request.path.clone(),
                    expected_revision: request.expected_revision.clone(),
                    current_revision: latest_rev,
                    reason: format!(
                        "concurrent modification detected while committing {}",
                        request.path
                    ),
                };
                record.conflict = Some(conflict.clone());
                self.save_operation(&record)?;
                return Err(AgentWriteError::conflict(conflict));
            }
        }

        #[cfg(test)]
        if let Some(hook) = hook.as_mut() {
            hook(CommitPoint::AfterReplaceBeforeAck)?;
        }
        #[cfg(not(test))]
        let _ = &mut hook;

        let receipt = AgentWriteReceipt {
            operation_id: record.request.operation_id.clone(),
            path: record.request.path.clone(),
            previous_revision: record.previous_revision.clone(),
            revision: wanted_revision,
            outcome: WriteOutcome::Written,
        };
        record.receipt = Some(receipt.clone());
        self.save_operation(&record).map_err(|e| {
            AgentWriteError::new(
                AgentWriteErrorCode::Indeterminate,
                format!(
                    "write committed on disk but acknowledgement failed: {}",
                    e.message
                ),
            )
        })?;
        Ok(receipt)
    }

    /// Inspect a durable operation record (preimage, proposed bytes, receipt or conflict).
    pub fn operation_record(&self, operation_id: &str) -> Result<OperationRecord, AgentWriteError> {
        validate_id(operation_id, "operation_id")?;
        let _lock = self.lock()?;
        self.load_operation(operation_id)?.ok_or_else(|| {
            AgentWriteError::new(
                AgentWriteErrorCode::NotFound,
                format!("operation not found: {operation_id}"),
            )
        })
    }

    /// Store a reviewable proposal without touching the note.
    pub fn propose_edit(
        &self,
        request: ProposeEditRequest,
    ) -> Result<ProposeEditResult, AgentWriteError> {
        validate_vault_relative_path(&request.path)?;
        if let Some(rev) = &request.expected_revision {
            validate_revision(rev)?;
        }
        if request.content_base64.is_some() == request.edits.is_some() {
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidRequest,
                "provide exactly one of `content_base64` or `edits`",
            ));
        }
        let operation_id = match &request.operation_id {
            Some(id) => {
                validate_id(id, "operation_id")?;
                id.clone()
            }
            None => Uuid::new_v4().to_string(),
        };

        let req_digest = propose_request_digest(&request);

        let _lock = self.lock()?;
        self.try_finish_interrupted_accepts(Some(&request.path));

        // Check idempotency against the stored request digest (independent of current disk bytes).
        let existing_proposals = self.load_all_proposals_unlocked()?;
        if let Some(existing) = existing_proposals
            .iter()
            .find(|p| p.operation_id == operation_id)
        {
            let same_payload = if let Some(stored_digest) = &existing.request_digest {
                stored_digest == &req_digest
            } else {
                let base_match = existing.path == request.path
                    && existing.expected_revision == request.expected_revision
                    && existing.rationale == request.rationale
                    && existing.sources == request.sources;
                if let Some(b64) = &request.content_base64 {
                    base_match
                        && STANDARD
                            .decode(b64)
                            .ok()
                            .map(|b| bytes_revision(&b))
                            .as_deref()
                            == Some(existing.proposed_revision.as_str())
                } else {
                    base_match
                }
            };
            if same_payload {
                return Ok(ProposeEditResult {
                    proposal_id: existing.proposal_id.clone(),
                    operation_id: existing.operation_id.clone(),
                    path: existing.path.clone(),
                    expected_revision: existing.expected_revision.clone(),
                    proposed_revision: existing.proposed_revision.clone(),
                    status: existing.status,
                });
            }
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidRequest,
                "operation_id reused with different proposal parameters",
            ));
        }

        let current = read_vault_file_safe(&self.vault_root, &request.path)?;
        let current_revision = current.as_deref().map(bytes_revision);
        if current_revision != request.expected_revision {
            return Err(AgentWriteError::conflict(AgentWriteConflict {
                conflict_id: None,
                path: request.path.clone(),
                expected_revision: request.expected_revision.clone(),
                current_revision: current_revision.clone(),
                reason: format!(
                    "revision mismatch for {}: expected {:?}, current {:?}",
                    request.path, request.expected_revision, current_revision
                ),
            }));
        }

        let proposed = resolve_proposed_bytes(
            current.as_deref(),
            request.content_base64.as_deref(),
            request.edits.as_deref(),
        )?;
        let proposed_revision = bytes_revision(&proposed);
        let proposal_id = Uuid::new_v4().to_string();
        let proposal = AgentProposal {
            schema: PROPOSAL_SCHEMA.to_owned(),
            proposal_id: proposal_id.clone(),
            operation_id: operation_id.clone(),
            path: request.path.clone(),
            expected_revision: request.expected_revision.clone(),
            proposed_base64: STANDARD.encode(&proposed),
            proposed_revision: proposed_revision.clone(),
            rationale: request.rationale,
            sources: request.sources,
            status: ProposalStatus::Pending,
            created_at: Utc::now().to_rfc3339(),
            resolved_at: None,
            resulting_revision: None,
            conflict_current_revision: None,
            request_digest: Some(req_digest),
            edits: request.edits,
        };
        self.save_proposal_unlocked(&proposal)?;

        Ok(ProposeEditResult {
            proposal_id,
            operation_id,
            path: proposal.path,
            expected_revision: proposal.expected_revision,
            proposed_revision,
            status: ProposalStatus::Pending,
        })
    }

    fn proposal_path(&self, proposal_id: &str) -> PathBuf {
        self.proposals_dir().join(format!("{proposal_id}.json"))
    }

    fn save_proposal_unlocked(&self, proposal: &AgentProposal) -> Result<(), AgentWriteError> {
        self.persist_json(&self.proposal_path(&proposal.proposal_id), proposal)
    }

    fn load_proposal_unlocked(
        &self,
        proposal_id: &str,
    ) -> Result<Option<AgentProposal>, AgentWriteError> {
        let path = self.proposal_path(proposal_id);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|err| {
                AgentWriteError::new(
                    AgentWriteErrorCode::IoError,
                    format!("invalid proposal {proposal_id}: {err}"),
                )
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn load_all_proposals_unlocked(&self) -> Result<Vec<AgentProposal>, AgentWriteError> {
        let dir = self.proposals_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                if let Ok(proposal) = serde_json::from_slice::<AgentProposal>(&bytes) {
                    out.push(proposal);
                }
            }
        }
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.proposal_id.cmp(&b.proposal_id))
        });
        Ok(out)
    }

    pub fn list_proposals(
        &self,
        path_filter: Option<&str>,
        status_filter: Option<ProposalStatus>,
    ) -> Result<Vec<AgentProposalSummary>, AgentWriteError> {
        if let Some(p) = path_filter {
            validate_vault_relative_path(p)?;
        }
        let _lock = self.lock()?;
        self.try_finish_interrupted_accepts(path_filter);
        let proposals = self.load_all_proposals_unlocked()?;
        Ok(proposals
            .iter()
            .filter(|p| path_filter.is_none_or(|f| p.path == f))
            .filter(|p| status_filter.is_none_or(|s| p.status == s))
            .map(AgentProposalSummary::from)
            .collect())
    }

    pub fn pending_proposals_for_path(
        &self,
        rel_path: &str,
    ) -> Result<Vec<AgentProposal>, AgentWriteError> {
        validate_vault_relative_path(rel_path)?;
        let _lock = self.lock()?;
        self.try_finish_interrupted_accepts(Some(rel_path));
        let proposals = self.load_all_proposals_unlocked()?;
        Ok(proposals
            .into_iter()
            .filter(|p| p.path == rel_path && p.status == ProposalStatus::Pending)
            .collect())
    }

    pub fn proposal_status(&self, proposal_id: &str) -> Result<AgentProposal, AgentWriteError> {
        validate_id(proposal_id, "proposal_id")?;
        let _lock = self.lock()?;
        let proposal = self.existing_proposal_unlocked(proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            return Ok(proposal);
        }
        self.try_finish_interrupted_accepts(Some(&proposal.path));
        self.existing_proposal_unlocked(proposal_id)
    }

    fn existing_proposal_unlocked(
        &self,
        proposal_id: &str,
    ) -> Result<AgentProposal, AgentWriteError> {
        self.load_proposal_unlocked(proposal_id)?.ok_or_else(|| {
            AgentWriteError::new(
                AgentWriteErrorCode::NotFound,
                format!("proposal not found: {proposal_id}"),
            )
        })
    }

    pub fn reject_proposal(&self, proposal_id: &str) -> Result<AgentProposal, AgentWriteError> {
        validate_id(proposal_id, "proposal_id")?;
        let _lock = self.lock()?;
        let mut proposal = self.existing_proposal_unlocked(proposal_id)?;
        if proposal.status == ProposalStatus::Pending {
            // An Accept that already wrote the note cannot be rejected any more.
            self.finish_interrupted_accepts(Some(&proposal.path))?;
            proposal = self.existing_proposal_unlocked(proposal_id)?;
        }
        match proposal.status {
            ProposalStatus::Rejected => Ok(proposal),
            ProposalStatus::Accepted => Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidRequest,
                "cannot reject an already accepted proposal",
            )),
            ProposalStatus::Pending | ProposalStatus::Conflict => {
                proposal.status = ProposalStatus::Rejected;
                proposal.resolved_at = Some(Utc::now().to_rfc3339());
                self.save_proposal_unlocked(&proposal)?;
                Ok(proposal)
            }
        }
    }

    /// Accept a pending proposal using the revision-checked atomic write path.
    /// If the note changed since `propose_edit`, returns `conflict` and never overwrites. Pending
    /// proposals of the same base revision then follow the note where that needs no guess.
    /// If the proposal itself is no longer as `shown`, returns `proposal_changed`: nothing is
    /// written and it stays pending.
    pub fn accept_proposal(
        &self,
        shown: &ShownProposal,
    ) -> Result<AcceptProposalResult, AgentWriteError> {
        self.accept_proposal_inner(shown, &mut |_| Ok(()))
    }

    /// One lock covers the note write and the other proposals. Order on disk: note, its receipt,
    /// the moved proposals, and last this proposal's `Accepted`. Until that last step the pending
    /// proposal with a committed operation tells `finish_interrupted_accepts` to resume.
    fn accept_proposal_inner(
        &self,
        shown: &ShownProposal,
        hook: &mut dyn FnMut(CommitPoint) -> Result<(), AgentWriteError>,
    ) -> Result<AcceptProposalResult, AgentWriteError> {
        let proposal_id = shown.proposal_id.as_str();
        validate_id(proposal_id, "proposal_id")?;
        let _lock = self.lock()?;
        let mut proposal = self.existing_proposal_unlocked(proposal_id)?;
        if proposal.status == ProposalStatus::Pending {
            self.finish_interrupted_accepts(Some(&proposal.path))?;
            proposal = self.existing_proposal_unlocked(proposal_id)?;
        }
        if proposal.status == ProposalStatus::Accepted {
            let rev = proposal
                .resulting_revision
                .clone()
                .unwrap_or_else(|| proposal.proposed_revision.clone());
            return Ok(AcceptProposalResult {
                previous_revision: proposal.expected_revision.clone(),
                revision: rev,
                proposal,
            });
        }
        if proposal.status != ProposalStatus::Pending {
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidRequest,
                format!(
                    "proposal {proposal_id} is {:?}, not pending",
                    proposal.status
                ),
            ));
        }

        if proposal.shown() != *shown {
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::ProposalChanged,
                "the proposal changed after it was shown; nothing was written",
            ));
        }

        let write_req = self.accept_request(&proposal)?;
        let operation_id = write_req.operation_id.clone();
        // Explicit user Accept is allowed for any vault folder (bypasses direct-write allowlist),
        // while still enforcing the exact SourceWrite revision check and atomic replacement.
        match self.write_source_locked(write_req, false, Some(&mut *hook)) {
            Ok(receipt) => {
                hook(CommitPoint::AckedBeforeRebase)?;
                let updated = self
                    .finish_accept(proposal, &operation_id, &receipt, hook)
                    .map_err(|err| {
                        AgentWriteError::new(
                            AgentWriteErrorCode::Indeterminate,
                            format!(
                                "the edit is in the note, but the proposals were not updated: {}",
                                err.message
                            ),
                        )
                    })?;
                Ok(AcceptProposalResult {
                    proposal: updated,
                    previous_revision: receipt.previous_revision,
                    revision: receipt.revision,
                })
            }
            Err(err) if err.code == AgentWriteErrorCode::Conflict => {
                proposal.status = ProposalStatus::Conflict;
                proposal.conflict_current_revision = err
                    .conflict
                    .as_ref()
                    .and_then(|c| c.current_revision.clone());
                proposal.resolved_at = Some(Utc::now().to_rfc3339());
                let _ = self.save_proposal_unlocked(&proposal);
                Err(err)
            }
            Err(err) => Err(err),
        }
    }
}

pub fn path_matches_allowed_folders(rel_path: &str, allowed_folders: &[String]) -> bool {
    allowed_folders.iter().any(|folder| {
        let folder = folder.trim_matches('/');
        !folder.is_empty()
            && rel_path
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn propose_request_digest(request: &ProposeEditRequest) -> String {
    #[derive(Serialize)]
    struct CanonicalPropose<'a> {
        path: &'a str,
        expected_revision: &'a Option<String>,
        content_base64: &'a Option<String>,
        edits: &'a Option<Vec<ByteRangeEdit>>,
        rationale: &'a str,
        sources: &'a [String],
    }
    let canonical = CanonicalPropose {
        path: &request.path,
        expected_revision: &request.expected_revision,
        content_base64: &request.content_base64,
        edits: &request.edits,
        rationale: &request.rationale,
        sources: &request.sources,
    };
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    bytes_revision(&bytes)
}

/// Compare an editor buffer (which may normalize CRLF -> LF and/or strip a UTF-8 BOM for display)
/// against `expected_revision` in the exact byte representation of `disk_bytes`.
pub fn editor_buffer_matches_revision(
    disk_bytes: Option<&[u8]>,
    editor_text: &str,
    expected_revision: Option<&str>,
) -> bool {
    let Some(expected) = expected_revision else {
        return disk_bytes.is_none() && editor_text.is_empty();
    };
    if bytes_revision(editor_text.as_bytes()) == expected {
        return true;
    }
    let Some(disk) = disk_bytes else {
        return false;
    };
    let has_bom = disk.starts_with(b"\xEF\xBB\xBF");
    let has_crlf = disk.windows(2).any(|w| w == b"\r\n");
    if !has_bom && !has_crlf {
        return false;
    }
    let mut reencoded = Vec::with_capacity(editor_text.len() + 16);
    if has_bom && !editor_text.starts_with('\u{feff}') {
        reencoded.extend_from_slice(b"\xEF\xBB\xBF");
    }
    if has_crlf && !editor_text.contains("\r\n") {
        for (idx, part) in editor_text.split('\n').enumerate() {
            if idx > 0 {
                reencoded.extend_from_slice(b"\r\n");
            }
            reencoded.extend_from_slice(part.as_bytes());
        }
    } else {
        reencoded.extend_from_slice(editor_text.as_bytes());
    }
    bytes_revision(&reencoded) == expected
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Context(String),
    Removed(String),
    Added(String),
}

/// Compute a compact unified line diff between `current` and `proposed` for in-place UI review.
/// Lines are compared with their endings. Changed lines name them where they differ in the texts.
pub fn compute_line_diff(current: &str, proposed: &str) -> Vec<DiffLine> {
    let old_lines: Vec<&str> = current.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = proposed.split_inclusive('\n').collect();
    let every = || old_lines.iter().chain(&new_lines);
    let mixed = every().any(|line| line.ends_with("\r\n"))
        && every().any(|line| line.ends_with('\n') && !line.ends_with("\r\n"));
    let end_differs = !current.is_empty()
        && !proposed.is_empty()
        && current.ends_with('\n') != proposed.ends_with('\n');
    let text = |line: &str| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.strip_suffix('\r').unwrap_or(line).to_owned()
    };
    let changed = |line: &str| {
        let ending = match line {
            _ if !line.ends_with('\n') => end_differs.then_some(" [no line ending]"),
            _ if line.ends_with("\r\n") => mixed.then_some(" [CRLF]"),
            _ => mixed.then_some(" [LF]"),
        };
        text(line) + ending.unwrap_or_default()
    };

    // Trim common prefix and suffix to keep the DP table small for large notes.
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    let mut diff = Vec::new();
    // Up to 2 context lines before the change.
    let ctx_start = prefix.saturating_sub(2);
    for line in &old_lines[ctx_start..prefix] {
        diff.push(DiffLine::Context(text(line)));
    }

    // Bound LCS DP to avoid quadratic blowup on huge diffs; fall back to removed+added block.
    if old_mid.len().saturating_mul(new_mid.len()) <= 40_000 {
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if old_mid[i] == new_mid[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                diff.push(DiffLine::Context(text(old_mid[i])));
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                diff.push(DiffLine::Removed(changed(old_mid[i])));
                i += 1;
            } else {
                diff.push(DiffLine::Added(changed(new_mid[j])));
                j += 1;
            }
        }
        while i < m {
            diff.push(DiffLine::Removed(changed(old_mid[i])));
            i += 1;
        }
        while j < n {
            diff.push(DiffLine::Added(changed(new_mid[j])));
            j += 1;
        }
    } else {
        for line in old_mid {
            diff.push(DiffLine::Removed(changed(line)));
        }
        for line in new_mid {
            diff.push(DiffLine::Added(changed(line)));
        }
    }

    // Up to 2 context lines after the change.
    let tail_start = old_lines.len() - suffix;
    let tail_end = (tail_start + 2).min(old_lines.len());
    for line in &old_lines[tail_start..tail_end] {
        diff.push(DiffLine::Context(text(line)));
    }

    diff
}

enum AtomicWriteOutcome {
    Written,
    ConcurrentConflict,
}

fn split_parent_and_name(
    vault_root: &Path,
    rel_path: &str,
) -> Result<(PathBuf, std::ffi::OsString), AgentWriteError> {
    let rel = Path::new(rel_path);
    let name = rel
        .file_name()
        .ok_or_else(|| AgentWriteError::new(AgentWriteErrorCode::InvalidPath, "missing file name"))?
        .to_os_string();
    let parent = match rel.parent() {
        Some(p) if !p.as_os_str().is_empty() => vault_root.join(p),
        _ => vault_root.to_path_buf(),
    };
    Ok((parent, name))
}

#[cfg(unix)]
fn read_vault_file_safe(
    vault_root: &Path,
    rel_path: &str,
) -> Result<Option<Vec<u8>>, AgentWriteError> {
    let (parent_path, name) = split_parent_and_name(vault_root, rel_path)?;
    let dir = match okilum_safe_write::unix_files::Directory::open(&parent_path) {
        Ok(dir) => dir,
        Err(err) => {
            if is_not_found(&err) {
                return Ok(None);
            }
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidPath,
                format!("cannot open parent of {rel_path}: {err}"),
            ));
        }
    };
    match dir.entry_exists(&name) {
        Ok(false) => Ok(None),
        Ok(true) => {
            let (bytes, _) = dir.read_bytes(&name).map_err(|err| {
                AgentWriteError::new(
                    AgentWriteErrorCode::InvalidPath,
                    format!("cannot read {rel_path}: {err}"),
                )
            })?;
            Ok(Some(bytes))
        }
        Err(err) => Err(AgentWriteError::new(
            AgentWriteErrorCode::IoError,
            format!("stat {rel_path}: {err}"),
        )),
    }
}

#[cfg(windows)]
fn read_vault_file_safe(
    vault_root: &Path,
    rel_path: &str,
) -> Result<Option<Vec<u8>>, AgentWriteError> {
    let (parent_path, name) = split_parent_and_name(vault_root, rel_path)?;
    let dir = match okilum_safe_write::windows_files::Directory::open(&parent_path) {
        Ok(dir) => dir,
        Err(err) => {
            if is_not_found(&err) {
                return Ok(None);
            }
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidPath,
                format!("cannot open parent of {rel_path}: {err}"),
            ));
        }
    };
    match dir.entry_exists(&name) {
        Ok(false) => Ok(None),
        Ok(true) => {
            let (_, bytes, _) = dir.read(&name).map_err(|err| {
                AgentWriteError::new(
                    AgentWriteErrorCode::InvalidPath,
                    format!("cannot read {rel_path}: {err}"),
                )
            })?;
            Ok(Some(bytes))
        }
        Err(err) => Err(AgentWriteError::new(
            AgentWriteErrorCode::IoError,
            format!("stat {rel_path}: {err}"),
        )),
    }
}

#[cfg(unix)]
fn atomic_write_vault_file(
    vault_root: &Path,
    rel_path: &str,
    expected: Option<&[u8]>,
    proposed: &[u8],
) -> Result<AtomicWriteOutcome, AgentWriteError> {
    let (parent_path, name) = split_parent_and_name(vault_root, rel_path)?;
    if expected.is_none() {
        ensure_parent_dirs_in_vault(vault_root, rel_path)?;
    }
    let dir = okilum_safe_write::unix_files::Directory::open(&parent_path).map_err(|err| {
        AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            format!("open parent of {rel_path}: {err}"),
        )
    })?;
    match expected {
        None => {
            let creation = dir.prepare_create(&parent_path, proposed).map_err(|err| {
                AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string())
            })?;
            match creation.publish_no_replace(&name) {
                Ok(()) => Ok(AtomicWriteOutcome::Written),
                Err(okilum_safe_write::unix_files::PublishCreateError::AlreadyExists(_)) => {
                    Ok(AtomicWriteOutcome::ConcurrentConflict)
                }
                Err(okilum_safe_write::unix_files::PublishCreateError::Other(err)) => Err(
                    AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string()),
                ),
            }
        }
        Some(expected_bytes) => {
            let identity = dir.regular_file_identity(&name).map_err(|err| {
                AgentWriteError::new(
                    AgentWriteErrorCode::InvalidPath,
                    format!("inspect {rel_path}: {err}"),
                )
            })?;
            let Some(prepared) = dir
                .prepare_replace(&parent_path, &name, identity, expected_bytes, proposed)
                .map_err(|err| {
                    AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string())
                })?
            else {
                return Ok(AtomicWriteOutcome::ConcurrentConflict);
            };
            match prepared.commit().map_err(|err| {
                AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string())
            })? {
                okilum_safe_write::unix_files::Replacement::Saved { preimage } => {
                    // Durable preimage is already persisted in operations/<operation_id>.json.
                    let _ = fs::remove_file(preimage);
                    Ok(AtomicWriteOutcome::Written)
                }
                okilum_safe_write::unix_files::Replacement::Conflict => {
                    Ok(AtomicWriteOutcome::ConcurrentConflict)
                }
                okilum_safe_write::unix_files::Replacement::ConflictWithBackup { preimage } => {
                    let _ = fs::remove_file(preimage);
                    Ok(AtomicWriteOutcome::ConcurrentConflict)
                }
            }
        }
    }
}

#[cfg(windows)]
fn atomic_write_vault_file(
    vault_root: &Path,
    rel_path: &str,
    expected: Option<&[u8]>,
    proposed: &[u8],
) -> Result<AtomicWriteOutcome, AgentWriteError> {
    let (parent_path, name) = split_parent_and_name(vault_root, rel_path)?;
    if expected.is_none() {
        ensure_parent_dirs_in_vault(vault_root, rel_path)?;
    }
    let dir = okilum_safe_write::windows_files::Directory::open(&parent_path).map_err(|err| {
        AgentWriteError::new(
            AgentWriteErrorCode::InvalidPath,
            format!("open parent of {rel_path}: {err}"),
        )
    })?;
    match expected {
        None => {
            dir.create(&name, proposed).map_err(|err| {
                AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string())
            })?;
            Ok(AtomicWriteOutcome::Written)
        }
        Some(expected_bytes) => {
            // `Directory::replace` is test-support only; release builds use the
            // production prepare/commit pair (same semantics: a byte mismatch
            // before preparation is a conflict).
            let io_error = |err: anyhow::Error| {
                AgentWriteError::new(AgentWriteErrorCode::IoError, err.to_string())
            };
            let Some(plan) = dir
                .prepare_replace(&name, expected_bytes, proposed)
                .map_err(io_error)?
            else {
                return Ok(AtomicWriteOutcome::ConcurrentConflict);
            };
            match plan.commit().map_err(io_error)? {
                okilum_safe_write::windows_files::Replacement::Saved { preimage } => {
                    let _ = fs::remove_file(preimage);
                    Ok(AtomicWriteOutcome::Written)
                }
                okilum_safe_write::windows_files::Replacement::Conflict
                | okilum_safe_write::windows_files::Replacement::ConflictWithBackup { .. }
                | okilum_safe_write::windows_files::Replacement::ConflictAfterRestore { .. }
                | okilum_safe_write::windows_files::Replacement::ForeignFileRecovered { .. } => {
                    Ok(AtomicWriteOutcome::ConcurrentConflict)
                }
            }
        }
    }
}

fn ensure_parent_dirs_in_vault(vault_root: &Path, rel_path: &str) -> Result<(), AgentWriteError> {
    let rel = Path::new(rel_path);
    let Some(parent) = rel.parent() else {
        return Ok(());
    };
    let mut current = vault_root.to_path_buf();
    for component in parent.components() {
        let Component::Normal(seg) = component else {
            return Err(AgentWriteError::new(
                AgentWriteErrorCode::InvalidPath,
                format!("invalid path component in {rel_path:?}"),
            ));
        };
        current.push(seg);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(AgentWriteError::new(
                    AgentWriteErrorCode::InvalidPath,
                    format!("symlinked folder refused: {}", current.display()),
                ));
            }
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(AgentWriteError::new(
                    AgentWriteErrorCode::InvalidPath,
                    format!("parent path is not a folder: {}", current.display()),
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn sync_parent_dir(vault_root: &Path, rel_path: &str) -> Result<(), AgentWriteError> {
    #[cfg(unix)]
    {
        let (parent_path, _) = split_parent_and_name(vault_root, rel_path)?;
        if let Ok(dir) = File::open(&parent_path) {
            dir.sync_all()?;
        }
    }
    #[cfg(not(unix))]
    let _ = (vault_root, rel_path);
    Ok(())
}

fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || {
                #[cfg(unix)]
                {
                    cause.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT)
                }
                #[cfg(not(unix))]
                {
                    false
                }
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env() -> (tempfile::TempDir, PathBuf, PathBuf, AgentWriteStore) {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        let state = temp.path().join("state");
        fs::create_dir_all(vault.join("Inbox")).unwrap();
        fs::create_dir_all(vault.join("Notes")).unwrap();
        fs::write(vault.join("Inbox/draft.md"), "# Draft\n\nHello world.\n").unwrap();
        fs::write(vault.join("Notes/plan.md"), "# Plan\n\nOriginal line.\n").unwrap();
        let store = AgentWriteStore::open(&vault, Some(&state)).unwrap();
        (temp, vault, state, store)
    }

    fn accept(
        store: &AgentWriteStore,
        proposal_id: &str,
    ) -> Result<AcceptProposalResult, AgentWriteError> {
        store.accept_proposal(&store.proposal_status(proposal_id)?.shown())
    }

    #[test]
    fn default_allowed_folders_is_empty_and_write_source_is_forbidden() {
        let (_tmp, vault, _state, store) = test_env();
        let settings = store.load_settings().unwrap();
        assert!(settings.allowed_folders.is_empty());

        let orig = fs::read(vault.join("Inbox/draft.md")).unwrap();
        let rev = bytes_revision(&orig);
        let err = store
            .write_source(AgentWriteRequest {
                path: "Inbox/draft.md".into(),
                expected_revision: Some(rev),
                content_base64: Some(STANDARD.encode(b"# Draft\n\nChanged.\n")),
                edits: None,
                operation_id: "op-forbidden-1".into(),
            })
            .unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::Forbidden);
        assert!(err.hint.as_deref().unwrap_or("").contains("propose_edit"));
        assert_eq!(fs::read(vault.join("Inbox/draft.md")).unwrap(), orig);
    }

    #[test]
    fn write_source_in_selected_folder_succeeds_and_is_idempotent() {
        let (_tmp, vault, _state, store) = test_env();
        store.add_allowed_folder("Inbox").unwrap();

        let orig = fs::read(vault.join("Inbox/draft.md")).unwrap();
        let orig_rev = bytes_revision(&orig);
        let next = b"# Draft\n\nUpdated directly.\n";
        let req = AgentWriteRequest {
            path: "Inbox/draft.md".into(),
            expected_revision: Some(orig_rev.clone()),
            content_base64: Some(STANDARD.encode(next)),
            edits: None,
            operation_id: "op-write-1".into(),
        };

        let receipt = store.write_source(req.clone()).unwrap();
        assert_eq!(receipt.outcome, WriteOutcome::Written);
        assert_eq!(
            receipt.previous_revision.as_deref(),
            Some(orig_rev.as_str())
        );
        assert_eq!(receipt.revision, bytes_revision(next));
        assert_eq!(fs::read(vault.join("Inbox/draft.md")).unwrap(), next);

        // Idempotent retry with same operation_id returns exact same receipt even after note changed.
        let retry = store.write_source(req).unwrap();
        assert_eq!(retry, receipt);

        // Reusing operation_id with different content is invalid_request.
        let reused_err = store
            .write_source(AgentWriteRequest {
                path: "Inbox/draft.md".into(),
                expected_revision: Some(orig_rev),
                content_base64: Some(STANDARD.encode(b"different")),
                edits: None,
                operation_id: "op-write-1".into(),
            })
            .unwrap_err();
        assert_eq!(reused_err.code, AgentWriteErrorCode::InvalidRequest);

        // Outside folder is still forbidden.
        let notes_orig = fs::read(vault.join("Notes/plan.md")).unwrap();
        let outside_err = store
            .write_source(AgentWriteRequest {
                path: "Notes/plan.md".into(),
                expected_revision: Some(bytes_revision(&notes_orig)),
                content_base64: Some(STANDARD.encode(b"nope")),
                edits: None,
                operation_id: "op-outside-1".into(),
            })
            .unwrap_err();
        assert_eq!(outside_err.code, AgentWriteErrorCode::Forbidden);
    }

    #[test]
    fn write_source_stale_revision_returns_conflict_never_overwrites() {
        let (_tmp, vault, _state, store) = test_env();
        store.add_allowed_folder("Inbox").unwrap();

        let orig = fs::read(vault.join("Inbox/draft.md")).unwrap();
        let stale_rev = bytes_revision(&orig);
        let user_edit = b"# Draft\n\nUser edited this.\n";
        fs::write(vault.join("Inbox/draft.md"), user_edit).unwrap();

        let err = store
            .write_source(AgentWriteRequest {
                path: "Inbox/draft.md".into(),
                expected_revision: Some(stale_rev.clone()),
                content_base64: Some(STANDARD.encode(b"# Draft\n\nAgent overwrite attempt.\n")),
                edits: None,
                operation_id: "op-stale-1".into(),
            })
            .unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::Conflict);
        let conflict = err.conflict.expect("conflict details");
        assert_eq!(conflict.conflict_id.as_deref(), Some("op-stale-1"));
        assert_eq!(
            conflict.expected_revision.as_deref(),
            Some(stale_rev.as_str())
        );
        assert_eq!(
            conflict.current_revision.as_deref(),
            Some(bytes_revision(user_edit).as_str())
        );
        // Note must remain untouched with zero conflict markers.
        assert_eq!(fs::read(vault.join("Inbox/draft.md")).unwrap(), user_edit);

        // Durable conflict record preserves preimage and proposed bytes.
        let rec = store.operation_record("op-stale-1").unwrap();
        assert!(rec.conflict.is_some());
        assert_eq!(
            rec.preimage_base64.as_deref(),
            Some(STANDARD.encode(user_edit).as_str())
        );
    }

    #[test]
    fn write_source_crash_between_replace_and_ack_reconciles() {
        let (_tmp, vault, _state, store) = test_env();
        store.add_allowed_folder("Inbox").unwrap();

        let orig = fs::read(vault.join("Inbox/draft.md")).unwrap();
        let orig_rev = bytes_revision(&orig);
        let next = b"# Draft\n\nCrash test content.\n";
        let req = AgentWriteRequest {
            path: "Inbox/draft.md".into(),
            expected_revision: Some(orig_rev.clone()),
            content_base64: Some(STANDARD.encode(next)),
            edits: None,
            operation_id: "op-crash-1".into(),
        };

        let crash = store
            .write_source_with_hook(req.clone(), |point| match point {
                CommitPoint::AfterReplaceBeforeAck => Err(AgentWriteError::new(
                    AgentWriteErrorCode::Indeterminate,
                    "simulated crash after replace before ack",
                )),
                _ => unreachable!("only an Accept gets here"),
            })
            .unwrap_err();
        assert_eq!(crash.code, AgentWriteErrorCode::Indeterminate);
        // Disk already has the replaced bytes, but journal has no receipt yet.
        assert_eq!(fs::read(vault.join("Inbox/draft.md")).unwrap(), next);
        assert!(store
            .operation_record("op-crash-1")
            .unwrap()
            .receipt
            .is_none());

        // Retrying the exact same operation_id reconciles cleanly and records the receipt.
        let reconciled = store.write_source(req).unwrap();
        assert_eq!(reconciled.outcome, WriteOutcome::Written);
        assert_eq!(
            reconciled.previous_revision.as_deref(),
            Some(orig_rev.as_str())
        );
        assert_eq!(reconciled.revision, bytes_revision(next));
        assert!(store
            .operation_record("op-crash-1")
            .unwrap()
            .receipt
            .is_some());
    }

    #[test]
    fn propose_accept_reject_and_stale_conflict() {
        let (_tmp, vault, _state, store) = test_env();
        let orig = fs::read(vault.join("Notes/plan.md")).unwrap();
        let orig_rev = bytes_revision(&orig);

        // 1. Propose edit using byte_range edits; note must stay untouched.
        let pos = std::str::from_utf8(&orig)
            .unwrap()
            .find("Original line.")
            .unwrap();
        let prop = store
            .propose_edit(ProposeEditRequest {
                path: "Notes/plan.md".into(),
                expected_revision: Some(orig_rev.clone()),
                content_base64: None,
                edits: Some(vec![ByteRangeEdit {
                    byte_range: [pos, pos + "Original line.".len()],
                    replacement: Some("Proposed line.".into()),
                    replacement_base64: None,
                }]),
                rationale: "Update plan line".into(),
                sources: vec!["Inbox/draft.md".into()],
                operation_id: Some("prop-op-1".into()),
            })
            .unwrap();
        assert_eq!(prop.status, ProposalStatus::Pending);
        assert_eq!(fs::read(vault.join("Notes/plan.md")).unwrap(), orig);

        // Idempotent retry returns same proposal_id.
        let prop_retry = store
            .propose_edit(ProposeEditRequest {
                path: "Notes/plan.md".into(),
                expected_revision: Some(orig_rev.clone()),
                content_base64: None,
                edits: Some(vec![ByteRangeEdit {
                    byte_range: [pos, pos + "Original line.".len()],
                    replacement: Some("Proposed line.".into()),
                    replacement_base64: None,
                }]),
                rationale: "Update plan line".into(),
                sources: vec!["Inbox/draft.md".into()],
                operation_id: Some("prop-op-1".into()),
            })
            .unwrap();
        assert_eq!(prop_retry.proposal_id, prop.proposal_id);

        // 2. Accept proposal -> note updated to new revision.
        let accepted = accept(&store, &prop.proposal_id).unwrap();
        assert_eq!(accepted.proposal.status, ProposalStatus::Accepted);
        assert_eq!(
            fs::read_to_string(vault.join("Notes/plan.md")).unwrap(),
            "# Plan\n\nProposed line.\n"
        );
        assert_ne!(accepted.revision, orig_rev);

        // 3. Propose another edit, then simulate user edit before accept -> conflict, no overwrite.
        let rev2 = accepted.revision;
        let prop2 = store
            .propose_edit(ProposeEditRequest {
                path: "Notes/plan.md".into(),
                expected_revision: Some(rev2),
                content_base64: Some(STANDARD.encode(b"# Plan\n\nAgent v2.\n")),
                edits: None,
                rationale: "Second edit".into(),
                sources: vec![],
                operation_id: Some("prop-op-2".into()),
            })
            .unwrap();
        let user_bytes = b"# Plan\n\nUser intervened.\n";
        fs::write(vault.join("Notes/plan.md"), user_bytes).unwrap();
        let err = accept(&store, &prop2.proposal_id).unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::Conflict);
        assert_eq!(fs::read(vault.join("Notes/plan.md")).unwrap(), user_bytes);
        assert_eq!(
            store.proposal_status(&prop2.proposal_id).unwrap().status,
            ProposalStatus::Conflict
        );

        // 4. Propose and reject -> note unchanged.
        let rev3 = bytes_revision(user_bytes);
        let prop3 = store
            .propose_edit(ProposeEditRequest {
                path: "Notes/plan.md".into(),
                expected_revision: Some(rev3),
                content_base64: Some(STANDARD.encode(b"# Plan\n\nShould be rejected.\n")),
                edits: None,
                rationale: "Reject me".into(),
                sources: vec![],
                operation_id: Some("prop-op-3".into()),
            })
            .unwrap();
        let rejected = store.reject_proposal(&prop3.proposal_id).unwrap();
        assert_eq!(rejected.status, ProposalStatus::Rejected);
        assert_eq!(fs::read(vault.join("Notes/plan.md")).unwrap(), user_bytes);
    }

    #[test]
    fn compute_line_diff_marks_removed_and_added_lines() {
        let diff = compute_line_diff("# Title\n\nOld line\nKeep\n", "# Title\n\nNew line\nKeep\n");
        assert!(diff.contains(&DiffLine::Removed("Old line".into())));
        assert!(diff.contains(&DiffLine::Added("New line".into())));
        assert!(diff.contains(&DiffLine::Context("Keep".into())));
    }

    #[test]
    fn a_change_of_line_endings_alone_is_visible() {
        use DiffLine::{Added, Context, Removed};
        let diff = |old: &str, new: &str| compute_line_diff(old, new);
        assert_eq!(
            diff("a\r\nb\r\n", "a\r\nb\n"),
            [
                Context("a".into()),
                Removed("b [CRLF]".into()),
                Added("b [LF]".into())
            ]
        );
        assert_eq!(
            diff("a\n", "a"),
            [Removed("a".into()), Added("a [no line ending]".into())]
        );
        // One kind of ending needs no label.
        assert_eq!(
            diff("a\r\n", "b\r\n"),
            [Removed("a".into()), Added("b".into())]
        );
        assert_eq!(diff("a", "b"), [Removed("a".into()), Added("b".into())]);
    }

    #[test]
    fn probe_review_crash_then_user_edit_blocks_path_forever() {
        let (_tmp, vault, _state, store) = test_env();
        store.add_allowed_folder("Inbox").unwrap();

        let orig = fs::read(vault.join("Inbox/draft.md")).unwrap();
        let orig_rev = bytes_revision(&orig);
        let crashed_next = b"# Draft\n\nCrashed write.\n";
        let crash_req = AgentWriteRequest {
            path: "Inbox/draft.md".into(),
            expected_revision: Some(orig_rev),
            content_base64: Some(STANDARD.encode(crashed_next)),
            edits: None,
            operation_id: "op-crash-stuck-1".into(),
        };

        // Crash between replace and ack.
        let err = store
            .write_source_with_hook(crash_req, |point| match point {
                CommitPoint::AfterReplaceBeforeAck => Err(AgentWriteError::new(
                    AgentWriteErrorCode::Indeterminate,
                    "simulated crash",
                )),
                _ => unreachable!("only an Accept gets here"),
            })
            .unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::Indeterminate);

        // User edits the note afterwards.
        let user_edit = b"# Draft\n\nUser edited after crash.\n";
        fs::write(vault.join("Inbox/draft.md"), user_edit).unwrap();
        let user_rev = bytes_revision(user_edit);

        // A fresh write_source with the user's current revision and a new operation_id must succeed
        // (reconciling the stuck intent as conflicted/superseded while preserving its preimage).
        let fresh_next = b"# Draft\n\nFresh agent write after user edit.\n";
        let receipt = store
            .write_source(AgentWriteRequest {
                path: "Inbox/draft.md".into(),
                expected_revision: Some(user_rev.clone()),
                content_base64: Some(STANDARD.encode(fresh_next)),
                edits: None,
                operation_id: "op-fresh-after-crash".into(),
            })
            .expect("fresh write_source should reconcile stuck intent and succeed");
        assert_eq!(receipt.outcome, WriteOutcome::Written);
        assert_eq!(fs::read(vault.join("Inbox/draft.md")).unwrap(), fresh_next);

        // Old crashed operation is finalized as conflict with recoverable preimage.
        let old_rec = store.operation_record("op-crash-stuck-1").unwrap();
        assert!(old_rec.conflict.is_some());
        assert_eq!(
            old_rec.preimage_base64.as_deref(),
            Some(STANDARD.encode(&orig).as_str())
        );

        // Proposal Accept on the path also works.
        let prop = store
            .propose_edit(ProposeEditRequest {
                path: "Inbox/draft.md".into(),
                expected_revision: Some(receipt.revision),
                content_base64: Some(STANDARD.encode(b"# Draft\n\nAccepted proposal.\n")),
                edits: None,
                rationale: "After reconcile".into(),
                sources: vec![],
                operation_id: Some("prop-after-reconcile".into()),
            })
            .unwrap();
        let accepted = accept(&store, &prop.proposal_id).unwrap();
        assert_eq!(accepted.proposal.status, ProposalStatus::Accepted);
    }

    #[test]
    fn probe_review_edit_splitting_utf8_is_rejected() {
        let (_tmp, vault, _state, store) = test_env();
        store.add_allowed_folder("Inbox").unwrap();

        let utf8_note = "é\n".as_bytes(); // [0xC3, 0xA9, 0x0A]
        fs::write(vault.join("Inbox/utf8.md"), utf8_note).unwrap();
        let rev = bytes_revision(utf8_note);

        let err = store
            .write_source(AgentWriteRequest {
                path: "Inbox/utf8.md".into(),
                expected_revision: Some(rev.clone()),
                content_base64: None,
                edits: Some(vec![ByteRangeEdit {
                    byte_range: [1, 1],
                    replacement: Some("x".into()),
                    replacement_base64: None,
                }]),
                operation_id: "op-utf8-split".into(),
            })
            .unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::InvalidRequest);
        assert_eq!(fs::read(vault.join("Inbox/utf8.md")).unwrap(), utf8_note);

        // Same rejection for propose_edit.
        let prop_err = store
            .propose_edit(ProposeEditRequest {
                path: "Inbox/utf8.md".into(),
                expected_revision: Some(rev),
                content_base64: None,
                edits: Some(vec![ByteRangeEdit {
                    byte_range: [1, 1],
                    replacement: Some("x".into()),
                    replacement_base64: None,
                }]),
                rationale: "bad split".into(),
                sources: vec![],
                operation_id: Some("prop-utf8-split".into()),
            })
            .unwrap_err();
        assert_eq!(prop_err.code, AgentWriteErrorCode::InvalidRequest);
    }

    #[test]
    fn probe_review_propose_retry_after_note_change_is_idempotent() {
        let (_tmp, vault, _state, store) = test_env();
        let orig = fs::read(vault.join("Notes/plan.md")).unwrap();
        let orig_rev = bytes_revision(&orig);
        let pos = std::str::from_utf8(&orig)
            .unwrap()
            .find("Original line.")
            .unwrap();

        let req = ProposeEditRequest {
            path: "Notes/plan.md".into(),
            expected_revision: Some(orig_rev),
            content_base64: None,
            edits: Some(vec![ByteRangeEdit {
                byte_range: [pos, pos + "Original line.".len()],
                replacement: Some("Proposed line.".into()),
                replacement_base64: None,
            }]),
            rationale: "Idempotent retry test".into(),
            sources: vec![],
            operation_id: Some("prop-retry-after-edit".into()),
        };

        let first = store.propose_edit(req.clone()).unwrap();

        // User modifies the note on disk (even making it shorter than `pos`!).
        fs::write(vault.join("Notes/plan.md"), b"# Short\n").unwrap();

        // Identical retry with same operation_id must return the recorded proposal, not invalid_request.
        let retry = store
            .propose_edit(req)
            .expect("identical propose_edit retry must be idempotent even after note changed");
        assert_eq!(retry.proposal_id, first.proposal_id);
        assert_eq!(retry.proposed_revision, first.proposed_revision);
    }

    #[test]
    fn probe_review_resume_after_folder_removed_is_forbidden() {
        let (_tmp, vault, _state, store) = test_env();
        store.add_allowed_folder("Inbox").unwrap();

        let orig = fs::read(vault.join("Inbox/draft.md")).unwrap();
        let orig_rev = bytes_revision(&orig);
        let next = b"# Draft\n\nShould not complete after folder removed.\n";
        let req = AgentWriteRequest {
            path: "Inbox/draft.md".into(),
            expected_revision: Some(orig_rev.clone()),
            content_base64: Some(STANDARD.encode(next)),
            edits: None,
            operation_id: "op-removed-folder-1".into(),
        };

        // Stage a durable pending operation (as if crashed after persisting intent before replace).
        let pending_record = OperationRecord {
            schema: OPERATION_SCHEMA.to_owned(),
            request: req.clone(),
            preimage_base64: Some(STANDARD.encode(&orig)),
            previous_revision: Some(orig_rev),
            proposed_base64: Some(STANDARD.encode(next)),
            wanted_revision: Some(bytes_revision(next)),
            receipt: None,
            conflict: None,
            divergent_observations_base64: Vec::new(),
        };
        store.save_operation(&pending_record).unwrap();

        // User removes Inbox from Settings -> Agents before the retry.
        store.remove_allowed_folder("Inbox").unwrap();

        let err = store.write_source(req).unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::Forbidden);
        assert_eq!(fs::read(vault.join("Inbox/draft.md")).unwrap(), orig);
    }

    #[test]
    fn editor_buffer_matches_crlf_and_bom_without_false_conflict() {
        let disk_crlf_bom = b"\xEF\xBB\xBF# Title\r\n\r\nBody line.\r\n";
        let expected_rev = bytes_revision(disk_crlf_bom);
        // Editor normalizes BOM away and CRLF -> LF.
        let editor_normalized = "# Title\n\nBody line.\n";
        assert!(editor_buffer_matches_revision(
            Some(disk_crlf_bom),
            editor_normalized,
            Some(&expected_rev)
        ));
        // Actual user edit still fails the check (real conflict).
        let editor_modified = "# Title\n\nUser changed this.\n";
        assert!(!editor_buffer_matches_revision(
            Some(disk_crlf_bom),
            editor_modified,
            Some(&expected_rev)
        ));
    }
}
