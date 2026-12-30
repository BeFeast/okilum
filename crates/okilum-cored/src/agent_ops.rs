//! Shared agent read/search/write operations for MCP and the agent CLI (#3966).

use std::path::Path;

use okilum_core::{ir, render_html, Resolution, Searcher, Vault};
use serde_json::{json, Value};

use crate::view_cmd::{self, ValidateRequest};

pub enum AgentOpResult {
    Success(Value),
    Source(okilum_core::agent_source::AgentSourceError),
    Write(okilum_core::agent_write::AgentWriteError),
    Failed(String),
}

pub struct SearchIndex<'a> {
    directory: &'a Path,
    searcher: Option<Searcher>,
}

impl<'a> SearchIndex<'a> {
    pub fn new(directory: &'a Path) -> Self {
        Self {
            directory,
            searcher: None,
        }
    }

    fn get(&mut self, vault: &Vault) -> Result<&Searcher, anyhow::Error> {
        if self.searcher.is_none() {
            self.searcher = Some(Searcher::open_or_build(vault, self.directory)?);
        }
        Ok(self.searcher.as_ref().expect("opened search index"))
    }
}

pub fn call_agent_op(
    vault: &Vault,
    search: &mut SearchIndex<'_>,
    state_dir: Option<&Path>,
    name: &str,
    args: &Value,
) -> AgentOpResult {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "list_notes" => AgentOpResult::Success(json!(vault.notes)),
        "search" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .clamp(1, 100) as usize;
            match search
                .get(vault)
                .and_then(|searcher| searcher.search(s("query"), limit))
            {
                Ok(hits) => AgentOpResult::Success(json!(hits)),
                Err(e) => AgentOpResult::Failed(e.to_string()),
            }
        }
        "read_note" => match okilum_core::render::note_source(vault, s("path")) {
            Ok(src) => AgentOpResult::Success(json!({"text": src})),
            Err(e) => AgentOpResult::Failed(e.to_string()),
        },
        "read_source" => match okilum_core::agent_source::read_source(vault, s("path")) {
            Ok(res) => AgentOpResult::Success(serde_json::to_value(res).unwrap()),
            Err(e) => AgentOpResult::Source(e),
        },
        "note_outline" => match okilum_core::agent_source::note_outline(vault, s("path")) {
            Ok(res) => AgentOpResult::Success(serde_json::to_value(res).unwrap()),
            Err(e) => AgentOpResult::Source(e),
        },
        "read_fragment" => {
            match okilum_core::agent_source::read_fragment(vault, s("address"), s("from")) {
                Ok(res) => AgentOpResult::Success(serde_json::to_value(res).unwrap()),
                Err(e) => AgentOpResult::Source(e),
            }
        }
        "render_note" => match render_html(vault, s("path"), "InspiredGitHub") {
            Ok(html) => AgentOpResult::Success(json!({"html": html})),
            Err(e) => AgentOpResult::Failed(e.to_string()),
        },
        "note_blocks" => match ir::build_doc(vault, s("path")) {
            Ok(d) => AgentOpResult::Success(json!({"doc": d})),
            Err(e) => AgentOpResult::Failed(e.to_string()),
        },
        "backlinks" => AgentOpResult::Success(json!({"backlinks": vault.backlinks(s("path"))})),
        "resolve_link" => {
            let r = match vault.resolve_from(s("target"), s("from")) {
                Resolution::Resolved { path } => json!({"kind": "resolved", "path": path}),
                Resolution::Ambiguous { candidates } => {
                    json!({"kind": "ambiguous", "candidates": candidates})
                }
                Resolution::Unresolved => json!({"kind": "unresolved"}),
            };
            AgentOpResult::Success(r)
        }
        "explain_hit" => match search
            .get(vault)
            .and_then(|searcher| searcher.explain(s("query"), s("path")))
        {
            Ok(e) => AgentOpResult::Success(json!({"explanation": e})),
            Err(e) => AgentOpResult::Failed(e.to_string()),
        },
        "run_view" => match run_view(&vault.root, args) {
            Ok(v) => AgentOpResult::Success(v),
            Err(e) => AgentOpResult::Failed(format!("{e:#}")),
        },
        "validate_view" => match validate_view(&vault.root, args) {
            Ok(v) => AgentOpResult::Success(v),
            Err(e) => AgentOpResult::Failed(format!("{e:#}")),
        },
        "propose_edit" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return AgentOpResult::Write(e),
                };
            let req: okilum_core::agent_write::ProposeEditRequest =
                match serde_json::from_value(args.clone()) {
                    Ok(req) => req,
                    Err(e) => {
                        return AgentOpResult::Write(
                            okilum_core::agent_write::AgentWriteError::new(
                                okilum_core::agent_write::AgentWriteErrorCode::InvalidRequest,
                                format!("invalid propose_edit arguments: {e}"),
                            ),
                        )
                    }
                };
            match store.propose_edit(req) {
                Ok(res) => AgentOpResult::Success(serde_json::to_value(res).unwrap()),
                Err(e) => AgentOpResult::Write(e),
            }
        }
        "list_proposals" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return AgentOpResult::Write(e),
                };
            let path = args.get("path").and_then(Value::as_str);
            let status = match args.get("status") {
                None | Some(Value::Null) => None,
                Some(v) => match serde_json::from_value(v.clone()) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        return AgentOpResult::Write(
                            okilum_core::agent_write::AgentWriteError::new(
                                okilum_core::agent_write::AgentWriteErrorCode::InvalidRequest,
                                format!("invalid status filter: {e}"),
                            ),
                        )
                    }
                },
            };
            match store.list_proposals(path, status) {
                Ok(list) => AgentOpResult::Success(json!({"proposals": list})),
                Err(e) => AgentOpResult::Write(e),
            }
        }
        "proposal_status" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return AgentOpResult::Write(e),
                };
            match store.proposal_status(s("proposal_id")) {
                Ok(proposal) => AgentOpResult::Success(serde_json::to_value(proposal).unwrap()),
                Err(e) => AgentOpResult::Write(e),
            }
        }
        "write_source" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return AgentOpResult::Write(e),
                };
            let req: okilum_core::agent_write::AgentWriteRequest =
                match serde_json::from_value(args.clone()) {
                    Ok(req) => req,
                    Err(e) => {
                        return AgentOpResult::Write(
                            okilum_core::agent_write::AgentWriteError::new(
                                okilum_core::agent_write::AgentWriteErrorCode::InvalidRequest,
                                format!("invalid write_source arguments: {e}"),
                            ),
                        )
                    }
                };
            match store.write_source(req) {
                Ok(receipt) => AgentOpResult::Success(serde_json::to_value(receipt).unwrap()),
                Err(e) => AgentOpResult::Write(e),
            }
        }
        other => AgentOpResult::Failed(format!("unknown operation: {other}")),
    }
}

fn run_view(root: &Path, args: &Value) -> anyhow::Result<Value> {
    let request = serde_json::from_value(args.clone())?;
    match view_cmd::run(root, request)? {
        Ok(result) => Ok(json!({
            "text": okilum_core::view::render_json(&result)?
        })),
        Err(findings) => Ok(json!({"findings": findings, "is_error": true})),
    }
}

fn validate_view(root: &Path, args: &Value) -> anyhow::Result<Value> {
    let request: ValidateRequest = serde_json::from_value(args.clone())?;
    let validation = view_cmd::validate(root, &request.path, false)?;
    Ok(json!({"validation": validation}))
}
