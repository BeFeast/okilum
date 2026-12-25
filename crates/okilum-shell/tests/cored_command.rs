//! `okilum cored …` through the real `okilum` executable (#4282): what an agent
//! on a computer with an installed Okilum runs to answer an edit batch.
//!
//! This target only starts the executable; it links nothing of the shell.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const NOTE: &str = "# Alpha\n\nold words\n";
#[cfg(feature = "linux-sprint")]
const NOTE_SHA256: &str = "a21c4a1f55d1f49232ddee1ef3e41d554365689585645f2e6493dfdb90eb096c";
/// A command that opens a window waits for its user; none here takes this long.
const LIMIT: Duration = Duration::from_secs(60);
const STALE: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

struct Profile {
    _temp: tempfile::TempDir,
    vault: PathBuf,
    state: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let (vault, state) = (temp.path().join("vault"), temp.path().join("state"));
        fs::create_dir(&vault).unwrap();
        fs::create_dir(&state).unwrap();
        fs::write(vault.join("Alpha.md"), NOTE).unwrap();
        Self {
            _temp: temp,
            vault,
            state,
        }
    }

    /// No display, so a start that gets as far as a window cannot succeed.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_okilum"));
        command
            .args(args)
            .current_dir(&self.vault)
            .env("OKILUM_STATE_DIR", &self.state)
            .env_remove("OKILUM_VAULT")
            .env_remove("OKILUM_INDEX_DIR")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        finish(&mut self.command(args))
    }

    /// Exactly one JSON line on stdout, nothing on stderr, and this exit code.
    fn json(&self, code: i32, args: &[&str]) -> Value {
        let output = self.run(args);
        let (out, err) = (text(&output.stdout), text(&output.stderr));
        assert_eq!(output.status.code(), Some(code), "{args:?}: {out}{err}");
        assert_eq!(err, "", "{args:?}");
        assert_eq!(out.lines().count(), 1, "{args:?}: {out}");
        serde_json::from_str(&out).unwrap()
    }

    fn propose(&self, code: i32, revision: &str) -> Value {
        self.propose_with(code, revision, &[])
    }

    fn propose_with(&self, code: i32, revision: &str, more: &[&str]) -> Value {
        let edits = json!([{"byte_range": [9, 18], "replacement": "new words"}]).to_string();
        let args = [
            "cored",
            "propose",
            "--vault",
            ".",
            "--path",
            "Alpha.md",
            "--expected-revision",
            revision,
            "--edits",
            &edits,
            "--operation-id",
            "anchor-1",
        ];
        self.json(code, &[&args[..], more].concat())
    }
}

/// The output of a command that ends by itself within the limit.
fn finish(command: &mut Command) -> Output {
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    finish_child(child, command)
}

fn finish_child(mut child: Child, command: &Command) -> Output {
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > LIMIT {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!("{command:?} did not end: {}", text(&output.stderr));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn an_agent_reads_a_note_and_stores_a_proposal() {
    let profile = Profile::new();
    let read = profile.json(0, &["cored", "read", "Alpha.md", "--vault", "."]);
    assert_eq!(read["text"], NOTE);
    let proposal = profile.propose(0, read["revision"].as_str().unwrap());
    assert_eq!(proposal["status"], "pending");

    // The app opens the vault by its full path and must see the same store.
    let vault = profile.vault.to_str().unwrap();
    let listed = profile.json(0, &["cored", "proposals", "--vault", vault]);
    assert_eq!(listed["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed["proposals"][0]["proposal_id"],
        proposal["proposal_id"]
    );

    let note = fs::read_to_string(profile.vault.join("Alpha.md")).unwrap();
    assert_eq!(note, NOTE);
    // No instance lock, diagnostic log, history or update file of an app start.
    let state: Vec<_> = fs::read_dir(&profile.state)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(state, ["agent-writes"]);
}

#[test]
fn refusals_have_their_own_exit_codes() {
    let profile = Profile::new();
    let read = profile.json(0, &["cored", "read", "Alpha.md", "--vault", "."]);
    let stale = profile.propose(12, STALE);
    assert_eq!(stale["error"], "conflict");
    assert_eq!(stale["current_revision"], read["revision"]);

    let missing = profile.json(10, &["cored", "read", "Beta.md", "--vault", "."]);
    assert_eq!(missing["error"], "not_found");

    for (code, args) in [
        (
            1,
            &["cored", "read", "Alpha.md", "--vault", "no-such-vault"][..],
        ),
        (2, &["cored", "read", "--vault", "."]),
        (2, &["cored", "no-such-command"]),
        (2, &["cored", "brain", "--help"]),
    ] {
        let output = profile.run(args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
        assert_ne!(text(&output.stderr), "", "{args:?}");
    }
}

fn a_command_must_be_named(with_vault: bool) {
    let profile = Profile::new();
    for args in [&["cored"][..], &["cored", "--vault", "."]] {
        let mut command = profile.command(args);
        if with_vault {
            command.env("OKILUM_VAULT", &profile.vault);
        }
        let output = finish(&mut command);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
        assert!(text(&output.stderr).contains("USAGE:"), "{args:?}");
    }
}

#[test]
fn a_command_must_be_named_without_okilum_vault() {
    a_command_must_be_named(false);
}

#[test]
fn a_command_must_be_named_with_okilum_vault() {
    a_command_must_be_named(true);
}

/// The instance lock shows an ordinary start of the app. `./cored` is the
/// control: it never named the subcommand.
#[cfg(target_os = "linux")]
fn a_sole_cored_opens_its_path(with_vault: bool) {
    for folder in [false, true] {
        for name in ["./cored", "cored"] {
            let profile = Profile::new();
            let path = profile.vault.join("cored");
            if folder {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, NOTE).unwrap();
            }
            let home = profile.state.with_file_name("home");
            fs::create_dir(&home).unwrap();
            let mut command = profile.command(&[name]);
            for variable in ["HOME", "TMPDIR", "XDG_RUNTIME_DIR"] {
                command.env(variable, &home);
            }
            for variable in ["CONFIG", "CACHE", "DATA", "STATE"] {
                command.env(format!("XDG_{variable}_HOME"), home.join(variable));
            }
            for variable in ["APPIMAGE", "APPDIR", "DBUS_SESSION_BUS_ADDRESS"] {
                command.env_remove(variable);
            }
            if with_vault {
                command.env("OKILUM_VAULT", &profile.vault);
            }
            let mut child = command
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let lock = profile.state.join("reader-instance.lock");
            let start = Instant::now();
            while !lock.exists() && start.elapsed() < LIMIT && child.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            let started = lock.exists();
            let _ = child.kill();
            child.wait().unwrap();
            assert!(started, "{name} folder={folder} OKILUM_VAULT={with_vault}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_sole_cored_that_exists_is_a_path_without_okilum_vault() {
    a_sole_cored_opens_its_path(false);
}

#[cfg(target_os = "linux")]
#[test]
fn a_sole_cored_that_exists_is_a_path_with_okilum_vault() {
    a_sole_cored_opens_its_path(true);
}

/// The same exit code and stderr as with a reader, so no panic and no complaint.
fn ends_quietly_without_a_reader(args: &[&str]) {
    let profile = Profile::new();
    let read = profile.run(args);
    assert_ne!(text(&read.stdout), "", "{args:?}");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut command = profile.command(args);
    let child = command
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let closed = finish_child(child, &command);
    assert_eq!(text(&closed.stderr), text(&read.stderr), "{args:?}");
    assert_eq!(closed.status.code(), read.status.code(), "{args:?}");
}

#[test]
fn a_closed_output_pipe_ends_an_agent_command_quietly() {
    ends_quietly_without_a_reader(&["cored", "read", "Alpha.md", "--vault", "."]);
}

#[test]
fn a_closed_output_pipe_ends_the_top_help_quietly() {
    ends_quietly_without_a_reader(&["cored", "--help"]);
}

#[test]
fn a_closed_output_pipe_ends_the_help_of_a_command_quietly() {
    for command in ["read", "view", "control-plane", "render", "index"] {
        ends_quietly_without_a_reader(&["cored", command, "--help"]);
    }
    ends_quietly_without_a_reader(&["cored", "skill", "install", "--help"]);
}

#[test]
fn a_closed_output_pipe_ends_control_plane_quietly() {
    ends_quietly_without_a_reader(&["cored", "control-plane", "--vault", "."]);
}

#[test]
fn a_closed_output_pipe_ends_view_and_render_quietly() {
    let views = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../okilum-core/tests/fixtures/views"
    );
    let view = ["cored", "view", "--vault", views, "@views/questions.md"];
    ends_quietly_without_a_reader(&view);
    ends_quietly_without_a_reader(&[&view[..], &["--validate"]].concat());
    let render = ["cored", "render", "--profile", "mobile", "Alpha.md"];
    ends_quietly_without_a_reader(&[&render[..], &["--vault", "."]].concat());
}

#[test]
fn a_closed_output_pipe_ends_the_mcp_server_quietly() {
    let profile = Profile::new();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut command = profile.command(&["cored", "mcp", "--vault", "."]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":1,"method":"ping"}}"#).unwrap();
    let closed = finish_child(child, &command);
    drop(input);
    assert_eq!(text(&closed.stderr), "");
    assert_eq!(closed.status.code(), Some(0));
}

/// Every file below `folder` with its bytes, and every folder.
fn contents(folder: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(contents(&path));
            found.insert(path, None);
        } else {
            let bytes = fs::read(&path).unwrap();
            found.insert(path, Some(bytes));
        }
    }
    found
}

#[cfg(not(feature = "linux-sprint"))]
#[test]
fn an_ordinary_build_keeps_the_state_dir_option() {
    let profile = Profile::new();
    let other = profile.state.with_file_name("other");
    let path = other.to_str().unwrap();
    let revision = profile.json(0, &["cored", "read", "Alpha.md", "--vault", "."]);
    let revision = revision["revision"].as_str().unwrap();
    profile.propose_with(0, revision, &["--state-dir", path]);
    assert!(!contents(&other).is_empty());
    assert!(contents(&profile.state).is_empty());
}

/// The profile of the installed app, which a Sprint build must not touch.
#[cfg(feature = "linux-sprint")]
#[test]
fn sprint_distribution_commands_refuse_another_state_folder() {
    let profile = Profile::new();
    fs::write(profile.state.join("update-session.json"), "{}").unwrap();
    let before = contents(&profile.state);
    let home = profile.state.with_file_name("home");
    fs::create_dir(&home).unwrap();
    let other = profile.state.to_str().unwrap();
    let edits = r#"[{"byte_range": [9, 18], "replacement": "new words"}]"#;
    let revision = format!("sha256:{NOTE_SHA256}");
    let revision = revision.as_str();
    let propose = [
        "--path",
        "Alpha.md",
        "--edits",
        edits,
        "--expected-revision",
    ];
    for command in [
        [&["propose"][..], &propose, &[revision]].concat(),
        vec!["proposals"],
        vec!["mcp"],
    ] {
        let args = [
            &["cored"],
            &command[..],
            &["--vault", ".", "--state-dir", other],
        ]
        .concat();
        let refused = finish(profile.command(&args).env("HOME", &home));
        assert_eq!(contents(&profile.state), before, "{args:?}");
        assert_eq!(refused.status.code(), Some(2), "{args:?}");
        assert_eq!(text(&refused.stdout), "", "{args:?}");
        assert!(text(&refused.stderr).contains("--state-dir"), "{args:?}");
        assert!(contents(&home).is_empty(), "{args:?}");
    }

    // OKILUM_STATE_DIR names it too (see `command`), and Sprint replaces it.
    let args = [&["cored"], &propose[..], &[revision, "--vault", "."]].concat();
    let args = [&args[..1], &["propose"], &args[1..]].concat();
    let stored = finish(profile.command(&args).env("HOME", &home));
    assert_eq!(stored.status.code(), Some(0), "{}", text(&stored.stderr));
    assert_eq!(contents(&profile.state), before);
    let sprint = home.join(".local/state/okilum-sprint/agent-writes");
    assert!(!contents(&sprint).is_empty());
}

/// A Sprint build keeps its own state, and refuses in text, never in a window.
#[cfg(feature = "linux-sprint")]
#[test]
fn sprint_distribution_commands_are_isolated_and_refuse_without_a_window() {
    let profile = Profile::new();
    let home = profile.state.with_file_name("home");
    let sprint = home.join(".local/state/okilum-sprint");
    fs::create_dir_all(&sprint).unwrap();
    let history = json!({"default_root": profile.vault}).to_string();
    fs::write(sprint.join("update-session.json"), history).unwrap();
    let args = ["cored", "read", "Alpha.md"];
    let read = finish(profile.command(&args).env("HOME", &home));
    assert_eq!(read.status.code(), Some(0), "{}", text(&read.stderr));

    let elsewhere = home.join("elsewhere");
    fs::rename(&sprint, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &sprint).unwrap();
    let refused = finish(profile.command(&args).env("HOME", &home));
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(text(&refused.stdout), "");
    assert!(text(&refused.stderr).contains("Refusing symlinked Sprint directory"));
}

#[test]
fn without_a_vault_argument_the_app_default_is_used() {
    let profile = Profile::new();
    let none = profile.json(1, &["cored", "read", "Alpha.md"]);
    assert!(none["message"].as_str().unwrap().contains("--vault"));

    let history = json!({"default_root": profile.vault}).to_string();
    fs::write(profile.state.join("update-session.json"), history).unwrap();
    let read = profile.json(0, &["cored", "read", "Alpha.md"]);
    assert_eq!(read["text"], NOTE);
}

#[test]
fn the_mcp_server_answers_while_its_input_stays_open() {
    let profile = Profile::new();
    let mut command = profile.command(&["cored", "mcp", "--vault", "."]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list"}}"#).unwrap();
    let output = child.stdout.take().unwrap();
    let (send, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(output).read_line(&mut line);
        let _ = send.send(line);
    });
    let Ok(line) = answer.recv_timeout(LIMIT) else {
        child.kill().unwrap();
        panic!("no answer while the input stays open");
    };
    let reply: Value = serde_json::from_str(&line).unwrap();
    let tools = reply["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "propose_edit"));
    drop(input);
    assert!(finish_child(child, &command).status.success());
}

#[test]
fn only_the_first_argument_selects_the_commands() {
    let profile = Profile::new();
    let help = profile.run(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(text(&help.stdout).contains("okilum cored <COMMAND>"));
    let option = profile.run(&["--no-such-option", "cored", "read", "Alpha.md"]);
    assert_eq!(option.status.code(), Some(2));
    assert_eq!(text(&option.stdout), "");
}

/// The words after `okilum cored` in `source`, `skill install` as one command.
fn named_commands(source: &str) -> BTreeSet<Vec<&str>> {
    source
        .split("okilum cored ")
        .skip(1)
        .filter_map(|rest| {
            let mut words = rest.split(|c: char| !c.is_ascii_lowercase() && c != '-');
            let command = words
                .next()
                .filter(|word| word.starts_with(|c: char| c.is_ascii_lowercase()))?;
            Some(match (command, words.next()) {
                ("skill", Some(action)) => vec![command, action],
                _ => vec![command],
            })
        })
        .collect()
}

#[test]
fn texts_for_agents_name_only_commands_of_this_executable() {
    let profile = Profile::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sources = [
        "skills/okilum/SKILL.md",
        "docs/agents.md",
        // The instructions of «Send batch».
        "crates/okilum-t3/src/edit_batch.rs",
    ];
    let mut texts: Vec<(String, String)> = sources
        .iter()
        .map(|path| {
            let text = fs::read_to_string(root.join(path)).unwrap();
            (path.to_string(), text)
        })
        .collect();
    for args in [
        &["cored", "--help"][..],
        &["cored", "read", "--help"],
        &["cored", "view", "--help"],
        &["cored", "control-plane", "--help"],
    ] {
        let help = profile.run(args);
        assert_eq!(help.status.code(), Some(0), "{args:?}");
        texts.push((args.join(" "), text(&help.stdout)));
    }
    for (name, text) in &texts {
        if name != "docs/agents.md" {
            assert!(!text.contains("okilum-cored"), "{name}");
        }
        let commands = named_commands(text);
        assert!(!commands.is_empty(), "{name}");
        for command in commands {
            let args = [&["cored"], &command[..], &["--help"]].concat();
            let output = profile.run(&args);
            assert_eq!(output.status.code(), Some(0), "{name}: {args:?}");
        }
    }
}
