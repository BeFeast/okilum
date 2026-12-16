//! MCP adapter over the same core the JSON-lines protocol exposes (#5).
//!
//! Depth 0 of the t3 integration decided at the spike: no editor patches, no
//! shell dependency, just a stdio JSON-RPC server that any MCP client can
//! spawn. Reader tools share their implementation with the JSON-lines
//! protocol. View tools share their implementation with the view CLI.
//!
//! Protocol version pinned to the MCP spec revision this was written against.
//! Only the subset needed for tools is implemented: `initialize`,
//! `tools/list`, `tools/call`, `ping`, and the `notifications/initialized`
//! no-op. Everything else returns method-not-found rather than pretending.

use std::{
    io::{BufRead, Write},
    path::Path,
};

use crate::view_cmd::{self, ValidateRequest};

use okilum_core::{ir, render_html, Resolution, Searcher, Vault};
use serde_json::{json, Value};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

fn tools() -> Value {
    json!([
        {
            "name": "list_notes",
            "description": "Every note in the vault, as vault-relative paths with titles.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "search",
            "description": "Full-text search over the vault. Supports phrases in quotes, AND by default, \
                            -negation, and field prefixes: title:, path:, tag:, heading:, links_to:, \
                            frontmatter.<key>:, date:[YYYY-MM-DD TO YYYY-MM-DD]. Falls back to \
                            one-typo fuzzy matching when the exact query finds nothing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 30}
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "read_note",
            "description": "A note's Markdown source for display (not for editing — use read_source \
                            for exact bytes and revision). Rewrites [[wikilinks]] to okilum:// links \
                            and strips frontmatter.",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string", "description": "vault-relative path"}},
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "read_source",
            "description": "Lossless exact bytes and SHA-256 revision of a vault-relative file \
                            (SourceRead contract: preserves frontmatter, wikilinks, CRLF, BOM; \
                            includes `text` only when valid UTF-8).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "vault-relative path"}
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "note_outline",
            "description": "Headings and `^id` blocks of a note, each with a stable address \
                            (`Note#Heading`, `Note#^id`), level (for headings), exact source byte \
                            range `[start, end)`, and the note's SHA-256 revision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "vault-relative path"}
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "read_fragment",
            "description": "Read a heading section or `^id` block by wikilink-style address \
                            (`Note#Heading` or `Note#^id`, optionally with `from` for relative \
                            targets). Returns exact fragment bytes/text, byte range, path, and \
                            note revision; returns `kind: ambiguous` with `candidates` when a \
                            note or heading is ambiguous.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "address": {
                        "type": "string",
                        "description": "Fragment address as in [[Note#Heading]] or [[Note#^id]]"
                    },
                    "from": {
                        "type": "string",
                        "description": "vault-relative path of the linking note; needed for ./, ../, or same-note #Heading targets"
                    }
                },
                "required": ["address"],
                "additionalProperties": false
            }
        },
        {
            "name": "render_note",
            "description": "A note rendered to HTML.",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "note_blocks",
            "description": "A note as a block-level IR (headings, paragraphs, lists, code, tables).",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "backlinks",
            "description": "Notes that link to this one, with the linking line. `ambiguous: true` \
                            marks a backlink whose source link named several notes.",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "resolve_link",
            "description": "Where a wikilink target points. Returns exactly one of: resolved (one path), \
                            ambiguous (several candidates — never silently picks one), unresolved.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string", "description": "the text inside [[...]]"},
                    "from": {"type": "string", "description": "vault-relative path of the linking note; needed for ./ and ../ targets"}
                },
                "required": ["target"],
                "additionalProperties": false
            }
        },
        {
            "name": "run_view",
            "description": "Run a declarative vault view and return the view_api: 0 JSON result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Vault-relative view file path"},
                    "args": {
                        "type": "object",
                        "additionalProperties": {"type": ["string", "number"]}
                    },
                    "as_of": {"type": "string", "format": "date-time"},
                    "all_fields": {"type": "boolean", "default": false}
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "validate_view",
            "description": "Validate a vault-relative view file or directory of views.",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "explain_hit",
            "description": "Why a note matched a query: the engine's scoring tree. Null if it is not a hit.",
            "inputSchema": {
                "type": "object",
                "properties": {"query": {"type": "string"}, "path": {"type": "string"}},
                "required": ["query", "path"],
                "additionalProperties": false
            }
        },
        {
            "name": "propose_edit",
            "description": "Store a reviewable edit proposal for a vault-relative note without modifying \
                            the note. Checks `expected_revision` (returns `conflict` with `current_revision` \
                            if stale). Provide either `content_base64` or non-overlapping `edits`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "vault-relative path"},
                    "expected_revision": {
                        "type": ["string", "null"],
                        "description": "sha256:<hex> revision from read_source, or null to propose creating a new note"
                    },
                    "content_base64": {"type": "string", "description": "complete proposed file bytes (base64)"},
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "byte_range": {
                                    "type": "array",
                                    "items": {"type": "integer", "minimum": 0},
                                    "minItems": 2,
                                    "maxItems": 2
                                },
                                "replacement": {"type": "string"},
                                "replacement_base64": {"type": "string"}
                            },
                            "required": ["byte_range"],
                            "additionalProperties": false
                        }
                    },
                    "rationale": {"type": "string"},
                    "sources": {"type": "array", "items": {"type": "string"}},
                    "operation_id": {"type": "string", "description": "idempotency key for safe retries"}
                },
                "required": ["path", "expected_revision"],
                "additionalProperties": false
            }
        },
        {
            "name": "list_proposals",
            "description": "List stored agent edit proposals for this vault, optionally filtered by `path` or `status`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "status": {"type": "string", "enum": ["pending", "accepted", "rejected", "conflict"]}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "proposal_status",
            "description": "Inspect the full durable state of a proposal by `proposal_id`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "proposal_id": {"type": "string"}
                },
                "required": ["proposal_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "write_source",
            "description": "Revision-checked direct source write into a folder explicitly selected by the \
                            user in Okilum Settings -> Agents (default: none). Outside selected folders \
                            returns `forbidden` with a hint to use `propose_edit`. Stale revisions always \
                            return `conflict` with a durable `conflict_id` and never overwrite.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "vault-relative path"},
                    "expected_revision": {
                        "type": ["string", "null"],
                        "description": "sha256:<hex> revision from read_source, or null for create-only"
                    },
                    "content_base64": {"type": "string"},
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "byte_range": {
                                    "type": "array",
                                    "items": {"type": "integer", "minimum": 0},
                                    "minItems": 2,
                                    "maxItems": 2
                                },
                                "replacement": {"type": "string"},
                                "replacement_base64": {"type": "string"}
                            },
                            "required": ["byte_range"],
                            "additionalProperties": false
                        }
                    },
                    "operation_id": {"type": "string", "description": "required idempotency key"}
                },
                "required": ["path", "expected_revision", "operation_id"],
                "additionalProperties": false
            }
        }
    ])
}

fn text_result(v: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": v.into()}]})
}

fn json_result(v: &Value) -> Value {
    // MCP content is text; structured data goes as pretty JSON so an agent
    // can read it and a client can parse it.
    text_result(serde_json::to_string_pretty(v).unwrap_or_default())
}

fn tool_error(msg: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": msg.into()}], "isError": true})
}

fn source_error(err: &okilum_core::agent_source::AgentSourceError) -> Value {
    let payload = json!({"error": err.code_str(), "message": err.message});
    tool_error(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| err.to_string()))
}

fn write_error(err: &okilum_core::agent_write::AgentWriteError) -> Value {
    let payload = err.to_json_value();
    tool_error(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| err.to_string()))
}

// Opening a disk index writes derived files. Defer it until a tool needs it,
// so a session using only view tools can use a read-only vault.
struct Search<'a> {
    directory: &'a Path,
    searcher: Option<Searcher>,
}

impl Search<'_> {
    fn get(&mut self, vault: &Vault) -> anyhow::Result<&Searcher> {
        if self.searcher.is_none() {
            self.searcher = Some(Searcher::open_or_build(vault, self.directory)?);
        }
        Ok(self.searcher.as_ref().expect("opened search index"))
    }
}

fn call_tool(
    vault: &Vault,
    search: &mut Search<'_>,
    state_dir: Option<&Path>,
    name: &str,
    args: &Value,
) -> Value {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "list_notes" => json_result(&json!(vault.notes)),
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
                Ok(hits) => json_result(&json!(hits)),
                Err(e) => tool_error(e.to_string()),
            }
        }
        "read_note" => match okilum_core::render::note_source(vault, s("path")) {
            Ok(src) => text_result(src),
            Err(e) => tool_error(e.to_string()),
        },
        "read_source" => match okilum_core::agent_source::read_source(vault, s("path")) {
            Ok(res) => json_result(&json!(res)),
            Err(e) => source_error(&e),
        },
        "note_outline" => match okilum_core::agent_source::note_outline(vault, s("path")) {
            Ok(res) => json_result(&json!(res)),
            Err(e) => source_error(&e),
        },
        "read_fragment" => {
            match okilum_core::agent_source::read_fragment(vault, s("address"), s("from")) {
                Ok(res) => json_result(&json!(res)),
                Err(e) => source_error(&e),
            }
        }
        "render_note" => match render_html(vault, s("path"), "InspiredGitHub") {
            Ok(html) => text_result(html),
            Err(e) => tool_error(e.to_string()),
        },
        "note_blocks" => match ir::build_doc(vault, s("path")) {
            Ok(d) => json_result(&json!(d)),
            Err(e) => tool_error(e.to_string()),
        },
        "backlinks" => json_result(&json!(vault.backlinks(s("path")))),
        "resolve_link" => {
            let r = match vault.resolve_from(s("target"), s("from")) {
                Resolution::Resolved { path } => json!({"kind": "resolved", "path": path}),
                Resolution::Ambiguous { candidates } => {
                    json!({"kind": "ambiguous", "candidates": candidates})
                }
                Resolution::Unresolved => json!({"kind": "unresolved"}),
            };
            json_result(&r)
        }
        "explain_hit" => {
            match search
                .get(vault)
                .and_then(|searcher| searcher.explain(s("query"), s("path")))
            {
                Ok(e) => json_result(&json!({"explanation": e})),
                Err(e) => tool_error(e.to_string()),
            }
        }
        "run_view" => run_view(&vault.root, args).unwrap_or_else(|e| tool_error(format!("{e:#}"))),
        "validate_view" => {
            validate_view(&vault.root, args).unwrap_or_else(|e| tool_error(format!("{e:#}")))
        }
        "propose_edit" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return write_error(&e),
                };
            let req: okilum_core::agent_write::ProposeEditRequest =
                match serde_json::from_value(args.clone()) {
                    Ok(req) => req,
                    Err(e) => {
                        return write_error(&okilum_core::agent_write::AgentWriteError::new(
                            okilum_core::agent_write::AgentWriteErrorCode::InvalidRequest,
                            format!("invalid propose_edit arguments: {e}"),
                        ))
                    }
                };
            match store.propose_edit(req) {
                Ok(res) => json_result(&json!(res)),
                Err(e) => write_error(&e),
            }
        }
        "list_proposals" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return write_error(&e),
                };
            let path = args.get("path").and_then(Value::as_str);
            let status = match args.get("status") {
                None | Some(Value::Null) => None,
                Some(v) => match serde_json::from_value(v.clone()) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        return write_error(&okilum_core::agent_write::AgentWriteError::new(
                            okilum_core::agent_write::AgentWriteErrorCode::InvalidRequest,
                            format!("invalid status filter: {e}"),
                        ))
                    }
                },
            };
            match store.list_proposals(path, status) {
                Ok(list) => json_result(&json!({"proposals": list})),
                Err(e) => write_error(&e),
            }
        }
        "proposal_status" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return write_error(&e),
                };
            match store.proposal_status(s("proposal_id")) {
                Ok(proposal) => json_result(&json!(proposal)),
                Err(e) => write_error(&e),
            }
        }
        "write_source" => {
            let store =
                match okilum_core::agent_write::AgentWriteStore::open(&vault.root, state_dir) {
                    Ok(store) => store,
                    Err(e) => return write_error(&e),
                };
            let req: okilum_core::agent_write::AgentWriteRequest =
                match serde_json::from_value(args.clone()) {
                    Ok(req) => req,
                    Err(e) => {
                        return write_error(&okilum_core::agent_write::AgentWriteError::new(
                            okilum_core::agent_write::AgentWriteErrorCode::InvalidRequest,
                            format!("invalid write_source arguments: {e}"),
                        ))
                    }
                };
            match store.write_source(req) {
                Ok(receipt) => json_result(&json!(receipt)),
                Err(e) => write_error(&e),
            }
        }
        other => tool_error(format!("unknown tool: {other}")),
    }
}

fn run_view(root: &Path, args: &Value) -> anyhow::Result<Value> {
    let request = serde_json::from_value(args.clone())?;
    Ok(match view_cmd::run(root, request)? {
        Ok(result) => text_result(okilum_core::view::render_json(&result)?),
        Err(findings) => tool_error(serde_json::to_string_pretty(&findings)?),
    })
}

fn validate_view(root: &Path, args: &Value) -> anyhow::Result<Value> {
    let request: ValidateRequest = serde_json::from_value(args.clone())?;
    let validation = view_cmd::validate(root, &request.path, false)?;
    Ok(text_result(serde_json::to_string_pretty(&validation)?))
}

fn rpc_error(id: Value, code: i64, msg: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg.into()}})
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Handle one JSON-RPC message. `None` for notifications, which get no reply.
fn handle(
    vault: &Vault,
    search: &mut Search<'_>,
    state_dir: Option<&Path>,
    line: &str,
) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(rpc_error(Value::Null, -32700, format!("parse error: {e}"))),
    };
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    // Notifications carry no id and expect no response.
    let id = id?;

    let result = match method {
        "initialize" => json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "okilum", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Local stdio MCP access to a plain-Markdown vault: lossless reads, \
                             proposals (propose_edit/list_proposals/proposal_status), and \
                             revision-checked write_source into folders the user selected in \
                             Settings -> Agents."
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            call_tool(vault, search, state_dir, name, &args)
        }
        other => return Some(rpc_error(id, -32601, format!("method not found: {other}"))),
    };
    Some(rpc_ok(id, result))
}

/// Serve MCP over stdio until stdin closes.
pub fn serve(vault: &Vault, index_dir: &Path, state_dir: Option<&Path>) -> anyhow::Result<()> {
    let mut search = Search {
        directory: index_dir,
        searcher: None,
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle(vault, &mut search, state_dir, &line) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}
