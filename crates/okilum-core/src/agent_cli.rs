//! Agent CLI helpers: exit codes and resolving the active vault from Reader state (#3966).

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::agent_write::{default_state_dir, AgentWriteError, AgentWriteErrorCode};

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_FOUND: i32 = 10;
pub const EXIT_FORBIDDEN: i32 = 11;
pub const EXIT_CONFLICT: i32 = 12;

const HISTORY_FILE: &str = "update-session.json";

#[derive(Debug, Deserialize)]
struct ReadingHistory {
    #[serde(default)]
    default_root: Option<PathBuf>,
    #[serde(default)]
    recent_roots: Vec<PathBuf>,
    #[serde(default)]
    last_documents: std::collections::BTreeMap<PathBuf, String>,
}

pub fn exit_for_source(code: crate::agent_source::AgentSourceErrorCode) -> i32 {
    match code {
        crate::agent_source::AgentSourceErrorCode::NotFound => EXIT_NOT_FOUND,
        _ => EXIT_ERROR,
    }
}

pub fn exit_for_write(code: AgentWriteErrorCode) -> i32 {
    match code {
        AgentWriteErrorCode::NotFound => EXIT_NOT_FOUND,
        AgentWriteErrorCode::Forbidden => EXIT_FORBIDDEN,
        AgentWriteErrorCode::Conflict => EXIT_CONFLICT,
        _ => EXIT_ERROR,
    }
}

/// Active Okilum vault when `--vault` is omitted: explicit default, else most recently listed.
pub fn configured_vault_path() -> Result<Option<PathBuf>, AgentWriteError> {
    let state = default_state_dir()?;
    let path = state.join(HISTORY_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path).map_err(|err| {
        AgentWriteError::new(
            AgentWriteErrorCode::IoError,
            format!("read {}: {err}", path.display()),
        )
    })?;
    let history: ReadingHistory = serde_json::from_slice(&bytes).map_err(|err| {
        AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            format!("invalid {}: {err}", path.display()),
        )
    })?;
    if let Some(root) = history.default_root {
        return Ok(Some(root));
    }
    let mut roots = history.recent_roots;
    for root in history.last_documents.keys() {
        if !roots.contains(root) {
            roots.push(root.clone());
        }
    }
    Ok(roots.into_iter().next())
}

pub fn resolve_vault_arg(vault: Option<&Path>) -> Result<PathBuf, AgentWriteError> {
    if let Some(path) = vault {
        return Ok(path.to_path_buf());
    }
    configured_vault_path()?.ok_or_else(|| {
        AgentWriteError::new(
            AgentWriteErrorCode::InvalidRequest,
            "no --vault and no configured active vault (open a vault in Okilum or set OKILUM_VAULT)",
        )
    })
}
