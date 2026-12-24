//! Agent-facing CLI subcommands over the same vault operations as MCP (#3966).

use std::io::Write;
use std::path::PathBuf;

use okilum_core::agent_cli::{
    exit_for_source, exit_for_write, resolve_vault_arg, EXIT_ERROR, EXIT_OK, EXIT_USAGE,
};
use okilum_core::Vault;

const INDEX_DIR_NAME: &str = ".okilum-index";
use serde_json::{json, Value};

use crate::agent_ops::{call_agent_op, AgentOpResult, SearchIndex};
use crate::program::{self, Usage};

const SKILL_MD: &str = include_str!("../../../skills/okilum/SKILL.md");

const USAGE: Usage = Usage::new(
    "\
Agent CLI (stable JSON on stdout, errors on stderr only for usage)

USAGE:
    okilum-cored search <QUERY> [--limit N] [--vault PATH] [--index-dir PATH] [--state-dir PATH]
    okilum-cored read <PATH> ...
    okilum-cored outline <PATH> ...
    okilum-cored fragment <ADDRESS> [--from PATH] ...
    okilum-cored backlinks <PATH> ...
    okilum-cored resolve <TARGET> [--from PATH] ...
    okilum-cored propose --path PATH --expected-revision REV [--content-base64 B64 | --edits JSON]
            [--rationale TEXT] [--sources JSON] [--operation-id ID] ...
    okilum-cored proposals [--path PATH] [--status pending|accepted|rejected|conflict] ...
    okilum-cored write --path PATH --expected-revision REV --operation-id ID
            [--content-base64 B64 | --edits JSON] ...
    okilum-cored skill install [--dest DIR]

    --vault defaults to the configured active Okilum vault (or OKILUM_VAULT).
    Exit codes: 0 ok, 2 usage, 10 not_found, 11 forbidden, 12 conflict, 1 other errors.
",
);

pub fn is_agent_command(name: &str) -> bool {
    matches!(
        name,
        "search"
            | "read"
            | "outline"
            | "fragment"
            | "backlinks"
            | "resolve"
            | "propose"
            | "proposals"
            | "write"
            | "skill"
    )
}

struct GlobalOpts {
    vault: Option<PathBuf>,
    index_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
}

impl GlobalOpts {
    fn parse(rest: &[String]) -> Result<(Self, Vec<String>), i32> {
        let mut vault = std::env::var_os("OKILUM_VAULT").map(PathBuf::from);
        let mut index_dir = std::env::var_os("OKILUM_INDEX_DIR").map(PathBuf::from);
        let mut state_dir = std::env::var_os("OKILUM_STATE_DIR").map(PathBuf::from);
        let mut positional = Vec::new();
        let mut i = 0;
        while i < rest.len() {
            match rest[i].as_str() {
                "--vault" => {
                    vault = Some(flag_value(rest, &mut i, "--vault")?);
                }
                "--index-dir" => {
                    index_dir = Some(flag_value(rest, &mut i, "--index-dir")?);
                }
                "--state-dir" => {
                    state_dir = Some(flag_value(rest, &mut i, "--state-dir")?);
                }
                "-h" | "--help" => {
                    print!("{USAGE}");
                    return Err(EXIT_OK);
                }
                other => {
                    positional.push(other.to_owned());
                    i += 1;
                }
            }
        }
        Ok((
            Self {
                vault,
                index_dir,
                state_dir,
            },
            positional,
        ))
    }
}

fn flag_value(rest: &[String], i: &mut usize, flag: &str) -> Result<PathBuf, i32> {
    *i += 1;
    let Some(value) = rest.get(*i).filter(|v| !v.starts_with('-')) else {
        eprintln!("missing value for {flag}\n{USAGE}");
        return Err(EXIT_USAGE);
    };
    *i += 1;
    Ok(PathBuf::from(value))
}

pub fn run_cli(command: &str, args: &[String]) -> i32 {
    if command == "skill" {
        return run_skill(args);
    }
    let (opts, positional) = match GlobalOpts::parse(args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let vault_path = match resolve_vault_arg(opts.vault.as_deref()) {
        Ok(p) => p,
        Err(err) => return emit_write_error(&err),
    };
    if !vault_path.is_dir() {
        eprintln!("not a directory: {}", vault_path.display());
        return EXIT_ERROR;
    }
    let vault = match Vault::scan(&vault_path) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("{err:#}");
            return EXIT_ERROR;
        }
    };
    let index_dir = opts
        .index_dir
        .unwrap_or_else(|| vault_path.join(INDEX_DIR_NAME));
    let mut search = SearchIndex::new(&index_dir);
    let (tool_name, tool_args) = match build_tool_args(command, &positional) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let result = call_agent_op(
        &vault,
        &mut search,
        opts.state_dir.as_deref(),
        tool_name,
        &tool_args,
    );
    emit_op_result(command, result)
}

fn build_tool_args(command: &str, rest: &[String]) -> Result<(&'static str, Value), i32> {
    let mut args = json!({});
    let tool_name = match command {
        "search" => {
            let query = rest.first().ok_or_else(|| {
                eprintln!("missing search query\n{USAGE}");
                EXIT_USAGE
            })?;
            args["query"] = json!(query);
            parse_limit(rest, &mut args)?;
            "search"
        }
        "read" => {
            let path = rest.first().ok_or_else(|| {
                eprintln!("missing path\n{USAGE}");
                EXIT_USAGE
            })?;
            args["path"] = json!(path);
            "read_source"
        }
        "outline" => {
            let path = rest.first().ok_or_else(|| {
                eprintln!("missing path\n{USAGE}");
                EXIT_USAGE
            })?;
            args["path"] = json!(path);
            "note_outline"
        }
        "backlinks" => {
            let path = rest.first().ok_or_else(|| {
                eprintln!("missing path\n{USAGE}");
                EXIT_USAGE
            })?;
            args["path"] = json!(path);
            "backlinks"
        }
        "fragment" => {
            let address = rest.first().ok_or_else(|| {
                eprintln!("missing fragment address\n{USAGE}");
                EXIT_USAGE
            })?;
            args["address"] = json!(address);
            if let Some(from) = flag_in_rest(rest, "--from") {
                args["from"] = json!(from);
            }
            "read_fragment"
        }
        "resolve" => {
            let target = rest.first().ok_or_else(|| {
                eprintln!("missing resolve target\n{USAGE}");
                EXIT_USAGE
            })?;
            args["target"] = json!(target);
            if let Some(from) = flag_in_rest(rest, "--from") {
                args["from"] = json!(from);
            }
            "resolve_link"
        }
        "proposals" => {
            if let Some(path) = flag_in_rest(rest, "--path") {
                args["path"] = json!(path);
            }
            if let Some(status) = flag_in_rest(rest, "--status") {
                args["status"] = json!(status);
            }
            "list_proposals"
        }
        "propose" => {
            merge_flags(rest, &mut args, false)?;
            "propose_edit"
        }
        "write" => {
            merge_flags(rest, &mut args, true)?;
            "write_source"
        }
        other => {
            eprintln!("unknown agent command: {other}\n{USAGE}");
            return Err(EXIT_USAGE);
        }
    };
    Ok((tool_name, args))
}

fn flag_in_rest(rest: &[String], flag: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == flag)
        .and_then(|i| rest.get(i + 1).cloned())
}

fn parse_limit(rest: &[String], args: &mut Value) -> Result<(), i32> {
    if let Some(limit) = flag_in_rest(rest, "--limit") {
        let n: u64 = limit.parse().map_err(|_| {
            eprintln!("invalid --limit\n{USAGE}");
            EXIT_USAGE
        })?;
        args["limit"] = json!(n);
    }
    Ok(())
}

fn merge_flags(rest: &[String], args: &mut Value, require_operation_id: bool) -> Result<(), i32> {
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--path"
            | "--expected-revision"
            | "--content-base64"
            | "--rationale"
            | "--operation-id" => {
                let key = rest[i].trim_start_matches("--").replace('-', "_");
                i += 1;
                let val = rest.get(i).ok_or_else(|| {
                    eprintln!("missing value\n{USAGE}");
                    EXIT_USAGE
                })?;
                if key == "expected_revision" && val == "null" {
                    args["expected_revision"] = Value::Null;
                } else {
                    args[key] = Value::String(val.clone());
                }
                i += 1;
            }
            "--sources" | "--edits" => {
                i += 1;
                let val = rest.get(i).ok_or_else(|| {
                    eprintln!("missing value\n{USAGE}");
                    EXIT_USAGE
                })?;
                let key = if rest[i - 1] == "--sources" {
                    "sources"
                } else {
                    "edits"
                };
                args[key] = serde_json::from_str(val).map_err(|err| {
                    eprintln!("invalid JSON for {key}: {err}");
                    EXIT_USAGE
                })?;
                i += 1;
            }
            other => {
                eprintln!("unknown flag: {other}\n{USAGE}");
                return Err(EXIT_USAGE);
            }
        }
    }
    if require_operation_id && args.get("operation_id").is_none() {
        eprintln!("--operation-id is required\n{USAGE}");
        return Err(EXIT_USAGE);
    }
    if args.get("path").is_none() || args.get("expected_revision").is_none() {
        eprintln!("--path and --expected-revision are required\n{USAGE}");
        return Err(EXIT_USAGE);
    }
    Ok(())
}

fn emit_op_result(command: &str, result: AgentOpResult) -> i32 {
    match result {
        AgentOpResult::Success(value) => {
            let mut out = json!({"ok": true});
            match command {
                "search" => {
                    out["hits"] = value;
                }
                _ => {
                    if let Some(obj) = value.as_object() {
                        for (k, v) in obj {
                            out[k] = v.clone();
                        }
                    } else {
                        out["result"] = value;
                    }
                }
            }
            print_json(&out, EXIT_OK)
        }
        AgentOpResult::Source(err) => emit_source_error(&err),
        AgentOpResult::Write(err) => emit_write_error(&err),
        AgentOpResult::Failed(msg) => {
            let out = json!({"ok": false, "error": "failed", "message": msg});
            print_json(&out, EXIT_ERROR)
        }
    }
}

fn emit_source_error(err: &okilum_core::agent_source::AgentSourceError) -> i32 {
    let out = json!({
        "ok": false,
        "error": err.code_str(),
        "message": err.message,
    });
    print_json(&out, exit_for_source(err.code))
}

fn emit_write_error(err: &okilum_core::agent_write::AgentWriteError) -> i32 {
    let mut out = err.to_json_value();
    if let Value::Object(obj) = &mut out {
        obj.insert("ok".into(), json!(false));
    } else {
        out = json!({"ok": false, "message": err.message});
    }
    print_json(&out, exit_for_write(err.code))
}

/// Prints the document and returns `code`. A reader that closed the pipe wants
/// no more output, so that ends quietly; any other failure is an error.
fn print_json(v: &Value, code: i32) -> i32 {
    match writeln!(std::io::stdout().lock(), "{v}") {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            eprintln!("cannot write the result: {error}");
            EXIT_ERROR
        }
        _ => code,
    }
}

fn run_skill(args: &[String]) -> i32 {
    let sub = args.first().map(String::as_str);
    if sub != Some("install") {
        let program = program::name();
        eprintln!("usage: {program} skill install [--dest DIR]\n{USAGE}");
        return EXIT_USAGE;
    }
    let mut dest: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dest" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    eprintln!("missing --dest value");
                    return EXIT_USAGE;
                };
                if path == "--dest" || path.starts_with('-') {
                    eprintln!("missing --dest value");
                    return EXIT_USAGE;
                }
                dest = Some(PathBuf::from(path));
                i += 1;
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                return EXIT_OK;
            }
            other => {
                eprintln!("unknown skill argument: {other}");
                return EXIT_USAGE;
            }
        }
    }
    let base = dest.unwrap_or_else(default_skill_dest);
    let skill_dir = base.join("okilum");
    if let Err(err) = std::fs::create_dir_all(&skill_dir) {
        eprintln!("{err}");
        return EXIT_ERROR;
    }
    let path = skill_dir.join("SKILL.md");
    if let Err(err) = std::fs::write(&path, SKILL_MD) {
        eprintln!("{err}");
        return EXIT_ERROR;
    }
    let out = json!({
        "ok": true,
        "installed": path.display().to_string(),
        "hint": "Cursor: ~/.cursor/skills/okilum/SKILL.md; Codex: ~/.agents/skills/okilum/SKILL.md; Claude: ~/.claude/skills/okilum/SKILL.md",
    });
    print_json(&out, EXIT_OK)
}

fn default_skill_dest() -> PathBuf {
    let home = std::env::var_os("HOME");
    #[cfg(windows)]
    let home = home.or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(home) = home {
        let home = PathBuf::from(home);
        if home.join(".cursor/skills").is_dir() || !home.join(".agents/skills").is_dir() {
            return home.join(".cursor/skills");
        }
        return home.join(".agents/skills");
    }
    PathBuf::from(".agents/skills")
}
