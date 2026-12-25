//! JSON-lines sidecar over stdin/stdout, plus the agent commands, `index`,
//! `mcp`, `view` and `control-plane`.
//!
//! Two programs run this library: the `okilum-cored` executable of a source
//! build, and the installed app as `okilum cored …` (#4282). No package ships
//! `okilum-cored`, so texts for users name the second form.
//!
//! This is the reusable half of Okilum: any second client - a web view, an MCP
//! adapter for agent tooling - reaches the vault through this frozen, read-only
//! protocol rather than through a private API. Protocol: `docs/PROTOCOL.md`.
//! `brain`, the separate `ai-brain/v1` service (`docs/ai-brain-service.md`), is
//! only in the `okilum-cored` executable (`main.rs`).

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
mod agent_cmd;
mod agent_ops;
mod control_plane_cmd;
mod mcp;
mod program;
mod view_cmd;

pub use program::Program;
use program::Usage;

use okilum_core::{html_profile, ir, render_html, Resolution, Searcher, Vault};

const USAGE: Usage = Usage::top(
    "\
okilum-cored - commands and a JSON-lines sidecar over an Okilum vault

USAGE:
    okilum-cored search|read|outline|fragment|backlinks|resolve ...
    okilum-cored propose|proposals|write ...
    okilum-cored skill install [--dest <DIR>]
    okilum-cored index|mcp --vault <PATH> [--index-dir <PATH>] [--state-dir <PATH>]
    okilum-cored render --profile mobile <NOTE> --vault <PATH>
    okilum-cored render --profile mobile --view-snapshot <FILE.json>
    okilum-cored view --help
    okilum-cored control-plane --vault <PATH> [--project <SLUG>] [--format json]

    The first three lines are the agent commands: one JSON document on stdout
            and distinct exit codes. See `okilum-cored read --help`.
    `index` builds the search index and exits.
    `mcp`   serves the Model Context Protocol (JSON-RPC over stdio) instead —
            the same operations as tools, for agent clients.
    `render` prints a complete HTML document for a vault-relative note or sealed view snapshot.
    `view`  runs or validates a read-only declarative vault view.
    `control-plane` prints the fold of the overseer's control-plane item logs.

    --vault may also be given as OKILUM_VAULT, and --index-dir as
    OKILUM_INDEX_DIR. Only the agent commands have a default vault, the one
    chosen in the app: guessing one is a good way to index the wrong directory.
",
);

/// Index directory name, created inside the vault unless overridden. Derived
/// data - deleting it must always be safe.
const INDEX_DIR_NAME: &str = ".okilum-index";

/// The app's subcommand: `okilum cored <COMMAND> …`.
const APP_SUBCOMMAND: &str = "cored";

/// The arguments after `okilum cored`.
pub struct AppCall(Vec<OsString>);

/// `Some` when this process was started as `okilum cored …`. The app asks first
/// of all, so that no step before the command can open a window. A sole `cored`
/// that names a file or folder here is that path, as for any other name.
pub fn app_call() -> Option<AppCall> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next()? != APP_SUBCOMMAND {
        return None;
    }
    let arguments: Vec<_> = arguments.collect();
    if arguments.is_empty() && Path::new(APP_SUBCOMMAND).exists() {
        return None;
    }
    Some(AppCall(arguments))
}

impl AppCall {
    /// Runs the command and returns the exit code. A command must be named:
    /// the JSON-lines server without one is only in `okilum-cored`.
    ///
    /// `isolate` prepares the state folder of a Sprint build. Such a build has
    /// `own_state` and refuses to be pointed at the folder of another Okilum.
    pub fn run(self, own_state: bool, isolate: impl FnOnce() -> Result<()>) -> i32 {
        Program {
            name: "okilum cored",
            more_help: "",
        }
        .select();
        let arguments: Result<Vec<_>, _> = self.0.into_iter().map(OsString::into_string).collect();
        let arguments = match arguments {
            Ok(arguments) => arguments,
            Err(argument) => {
                eprintln!("not valid UTF-8: {}", argument.to_string_lossy());
                return 2;
            }
        };
        let named = arguments.first().is_some_and(|command| {
            !command.starts_with('-') || matches!(command.as_str(), "-h" | "--help")
        });
        if !named {
            eprintln!("name a command\n{USAGE}");
            return 2;
        }
        if own_state && arguments.iter().any(|argument| argument == "--state-dir") {
            eprintln!("--state-dir is not available: a Sprint build keeps its own state");
            return 2;
        }
        if let Err(error) = isolate() {
            eprintln!("Linux Sprint isolation: {error:#}");
            return 1;
        }
        run(&arguments)
    }
}

/// Runs one command line without the program name and returns its exit code.
pub fn run(args: &[String]) -> i32 {
    dispatch(args).unwrap_or_else(|error| {
        eprintln!("Error: {error:?}");
        1
    })
}

fn dispatch(args: &[String]) -> Result<i32> {
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some(command) if agent_cmd::is_agent_command(command) => {
            Ok(agent_cmd::run_cli(command, rest))
        }
        Some("view") => Ok(view_cmd::run_cli(rest)),
        Some("control-plane") => Ok(control_plane_cmd::run_cli(rest)),
        Some("render") => render_cli(rest).map(|()| 0),
        _ => serve(args).map(|()| 0),
    }
}

/// `index`, `mcp` and the JSON-lines protocol.
fn serve(args: &[String]) -> Result<()> {
    let mut vault_root = std::env::var_os("OKILUM_VAULT").map(PathBuf::from);
    let mut index_dir_arg = std::env::var_os("OKILUM_INDEX_DIR").map(PathBuf::from);
    let mut state_dir_arg = std::env::var_os("OKILUM_STATE_DIR").map(PathBuf::from);
    let mut rest = args.iter();
    let mut do_index = false;
    let mut do_mcp = false;
    while let Some(a) = rest.next() {
        match a.as_str() {
            "index" => do_index = true,
            "mcp" => do_mcp = true,
            "--vault" => vault_root = Some(flag_value(&mut rest, "--vault")),
            "--index-dir" => index_dir_arg = Some(flag_value(&mut rest, "--index-dir")),
            "--state-dir" => state_dir_arg = Some(flag_value(&mut rest, "--state-dir")),
            "-h" | "--help" => {
                program::print(USAGE)?;
                return Ok(());
            }
            other => {
                eprintln!("unknown argument: {other}\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let Some(corpus) = vault_root else {
        eprintln!("--vault is required (or set OKILUM_VAULT)\n{USAGE}");
        std::process::exit(2);
    };
    let index_dir = index_dir_arg.unwrap_or_else(|| corpus.join(INDEX_DIR_NAME));

    if do_index {
        let t = std::time::Instant::now();
        let vault = Vault::scan(&corpus)?;
        eprintln!("scanned {} notes in {:?}", vault.notes.len(), t.elapsed());
        let t = std::time::Instant::now();
        Searcher::build(&vault, &index_dir)?;
        eprintln!("indexed into {} in {:?}", index_dir.display(), t.elapsed());
        return Ok(());
    }

    let vault = Vault::scan(&corpus)?;
    if do_mcp {
        // No readiness line: MCP clients speak first (initialize), and a stray
        // non-JSON-RPC line on stdout would break them.
        return mcp::serve(&vault, &index_dir, state_dir_arg.as_deref());
    }
    let searcher = Searcher::open_or_build(&vault, &index_dir)?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    // Readiness marker for JSON-lines clients (docs/PROTOCOL.md): one
    // `{"ready":true,"notes":N}` line before the first response.
    writeln!(
        out,
        "{}",
        json!({"ready": true, "notes": vault.notes.len()})
    )?;
    out.flush()?;

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let resp = handle(&vault, &searcher, &line);
        writeln!(out, "{resp}")?;
        out.flush()?;
    }
    Ok(())
}

fn render_cli(args: &[String]) -> Result<()> {
    let mut vault_root = None;
    let mut profile = None;
    let mut note = None;
    let mut snapshot_file = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--vault" => vault_root = Some(flag_value(&mut rest, "--vault")),
            "--profile" => profile = Some(flag_value(&mut rest, "--profile")),
            "--view-snapshot" => snapshot_file = Some(flag_value(&mut rest, "--view-snapshot")),
            "-h" | "--help" => {
                program::print(USAGE)?;
                return Ok(());
            }
            path if !path.starts_with('-') && note.is_none() => note = Some(path),
            other => anyhow::bail!("unknown render argument: {other}\n{USAGE}"),
        }
    }
    anyhow::ensure!(
        profile.as_deref() == Some(Path::new("mobile")),
        "render requires --profile mobile\n{USAGE}"
    );
    let html = if let Some(file) = snapshot_file {
        anyhow::ensure!(
            note.is_none() && vault_root.is_none(),
            "--view-snapshot takes a sealed file on its own\n{USAGE}"
        );
        let bytes = std::fs::read(&file)
            .with_context(|| format!("Read view snapshot {}", file.display()))?;
        let snapshot = serde_json::from_slice(&bytes)
            .with_context(|| format!("Load view snapshot {}", file.display()))?;
        html_profile::render_view_snapshot(&snapshot)
    } else {
        let note = note.ok_or_else(|| {
            anyhow::anyhow!("render requires a note path or --view-snapshot\n{USAGE}")
        })?;
        let vault_root = vault_root
            .or_else(|| std::env::var_os("OKILUM_VAULT").map(PathBuf::from))
            .ok_or_else(|| anyhow::anyhow!("--vault is required (or set OKILUM_VAULT)\n{USAGE}"))?;
        let vault = Vault::scan_metadata(&vault_root)?;
        html_profile::render_note(&vault, note)?
    };
    program::print(html)?;
    Ok(())
}

/// The value after `flag`. A missing value, or one that is itself a flag, is
/// rejected rather than taken: falling back to the environment or the default
/// index directory would quietly index somewhere the user never named. A path
/// that really starts with `-` can still be given as `./-name`.
fn flag_value<'a>(rest: &mut impl Iterator<Item = &'a String>, flag: &str) -> PathBuf {
    match rest.next() {
        Some(value) if !value.starts_with('-') => PathBuf::from(value),
        _ => {
            eprintln!("missing value for {flag}\n{USAGE}");
            std::process::exit(2);
        }
    }
}

fn handle(vault: &Vault, searcher: &Searcher, line: &str) -> String {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": format!("bad json: {e}")}).to_string(),
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    let result = match op {
        "list" => Ok(json!({"notes": vault.notes})),
        "render" => {
            let path = req.get("path").and_then(Value::as_str).unwrap_or("");
            render_html(vault, path, "InspiredGitHub")
                .map(|html| json!({"html": html, "title": vault.note_title(path)}))
        }
        "doc" => {
            let path = req.get("path").and_then(Value::as_str).unwrap_or("");
            ir::build_doc(vault, path).map(|d| json!({"doc": d}))
        }
        "backlinks" => {
            let path = req.get("path").and_then(Value::as_str).unwrap_or("");
            Ok(json!({"backlinks": vault.backlinks(path)}))
        }
        "search" => {
            let q = req.get("q").and_then(Value::as_str).unwrap_or("");
            searcher.search(q, 30).map(|hits| json!({"hits": hits}))
        }
        // v0.3: why did `path` match `q`? `explanation` is the engine's own
        // scoring tree as JSON text, or null when the note is not a hit at all.
        "explain" => {
            let q = req.get("q").and_then(Value::as_str).unwrap_or("");
            let p = req.get("path").and_then(Value::as_str).unwrap_or("");
            searcher.explain(q, p).map(|e| json!({"explanation": e}))
        }
        "resolve" => {
            let t = req.get("target").and_then(Value::as_str).unwrap_or("");
            // v0.2, optional: a `../` target is relative to the note that
            // contains it and cannot be resolved without knowing which.
            let from = req.get("from").and_then(Value::as_str).unwrap_or("");
            // `path` keeps its v0.1 meaning exactly: the resolved note, or null.
            // An ambiguous target reports null AND lists its candidates, so a
            // v0.1 client sees "unresolved" - wrong, but safe - while a v0.2
            // client can offer the choice. Reporting one candidate as `path`
            // would make old clients silently confident instead.
            match vault.resolve_from(t, from) {
                Resolution::Resolved { path } => Ok(json!({"path": path, "candidates": []})),
                Resolution::Ambiguous { candidates } => {
                    Ok(json!({"path": Value::Null, "candidates": candidates}))
                }
                Resolution::Unresolved => Ok(json!({"path": Value::Null, "candidates": []})),
            }
        }
        other => Err(anyhow::anyhow!("unknown op {other}")),
    };
    match result {
        Ok(mut v) => {
            let obj = v.as_object_mut().unwrap();
            obj.insert("ok".into(), json!(true));
            obj.insert("id".into(), id);
            v.to_string()
        }
        Err(e) => json!({"ok": false, "id": id, "error": e.to_string()}).to_string(),
    }
}
