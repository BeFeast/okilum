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

use std::{io::BufRead, path::Path};

use crate::agent_ops::{call_agent_op, AgentOpResult, SearchIndex};
use crate::program;

use okilum_core::Vault;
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
                            user in Okilum Settings -> Agents and T3 (default: none). Outside selected folders \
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

fn call_tool(
    vault: &Vault,
    search: &mut SearchIndex<'_>,
    state_dir: Option<&Path>,
    name: &str,
    args: &Value,
) -> Value {
    match call_agent_op(vault, search, state_dir, name, args) {
        AgentOpResult::Success(value) => mcp_success(name, value),
        AgentOpResult::Source(err) => source_error(&err),
        AgentOpResult::Write(err) => write_error(&err),
        AgentOpResult::Failed(msg) => tool_error(msg),
    }
}

fn mcp_success(name: &str, value: Value) -> Value {
    match name {
        "read_note" => text_result(value["text"].as_str().unwrap_or_default().to_owned()),
        "render_note" => text_result(value["html"].as_str().unwrap_or_default().to_owned()),
        "run_view" => {
            if value.get("is_error") == Some(&json!(true)) {
                tool_error(serde_json::to_string_pretty(&value["findings"]).unwrap_or_default())
            } else {
                text_result(value["text"].as_str().unwrap_or_default().to_owned())
            }
        }
        "validate_view" => {
            text_result(serde_json::to_string_pretty(&value["validation"]).unwrap_or_default())
        }
        "note_blocks" => json_result(&value["doc"].clone()),
        "backlinks" => json_result(&value["backlinks"].clone()),
        "list_proposals" => json_result(&value),
        _ => json_result(&value),
    }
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
    search: &mut SearchIndex<'_>,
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
                             Settings -> Agents and T3."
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
    let mut search = SearchIndex::new(index_dir);
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle(vault, &mut search, state_dir, &line) {
            let sent = program::write(format_args!("{resp}\n"));
            if sent.is_err() {
                // Nobody reads the answers any more, so the server ends.
                program::unless_closed(sent)?;
                return Ok(());
            }
        }
    }
    Ok(())
}
