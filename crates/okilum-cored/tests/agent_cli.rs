//! Agent-facing CLI: stable JSON on stdout and distinct exit codes (#3966).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

const EXIT_OK: i32 = 0;
const EXIT_USAGE: i32 = 2;
const EXIT_NOT_FOUND: i32 = 10;
const EXIT_FORBIDDEN: i32 = 11;
const EXIT_CONFLICT: i32 = 12;

static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Fixture {
    vault: PathBuf,
    state: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let vault = std::env::temp_dir().join(format!(
            "okilum-agent-cli-vault-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&vault);
        fs::create_dir_all(vault.join("notes")).unwrap();
        fs::write(
            vault.join("notes/alpha.md"),
            "---\ntitle: Alpha\n---\n\n# Alpha\n\nsearchable zarquon term.\n",
        )
        .unwrap();
        Self {
            vault,
            state: tempfile::tempdir().unwrap(),
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_okilum-cored"));
        command
            .args(args)
            .arg("--vault")
            .arg(&self.vault)
            .arg("--state-dir")
            .arg(self.state.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.output().expect("run okilum-cored")
    }

    fn json_stdout(&self, output: &Output) -> Value {
        assert!(
            output.stderr.is_empty(),
            "stderr must stay empty for agent JSON: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("stdout must be JSON")
    }
}

fn assert_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn search_read_propose_proposals_end_to_end_with_stable_json() {
    let f = Fixture::new();

    let search = f.run(&["search", "zarquon"]);
    assert_exit(&search, EXIT_OK);
    let hits = f.json_stdout(&search);
    assert!(hits["ok"].as_bool().unwrap());
    let paths: Vec<&str> = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"notes/alpha.md"), "{hits}");

    let read = f.run(&["read", "notes/alpha.md"]);
    assert_exit(&read, EXIT_OK);
    let src = f.json_stdout(&read);
    assert_eq!(src["path"], "notes/alpha.md");
    let rev = src["revision"].as_str().unwrap().to_string();
    assert!(rev.starts_with("sha256:"));

    let proposed = b"---\ntitle: Alpha\n---\n\n# Alpha\n\nCLI proposed body.\n";
    let propose = f.run(&[
        "propose",
        "--path",
        "notes/alpha.md",
        "--expected-revision",
        &rev,
        "--content-base64",
        &STANDARD.encode(proposed),
        "--rationale",
        "agent cli test",
        "--operation-id",
        "cli-prop-1",
    ]);
    assert_exit(&propose, EXIT_OK);
    let prop = f.json_stdout(&propose);
    let proposal_id = prop["proposal_id"].as_str().unwrap();
    assert_eq!(prop["status"], "pending");
    let orig_bytes = fs::read(f.vault.join("notes/alpha.md")).unwrap();
    assert!(orig_bytes
        .windows(b"zarquon".len())
        .any(|w| w == b"zarquon"));

    let proposals = f.run(&["proposals", "--path", "notes/alpha.md"]);
    assert_exit(&proposals, EXIT_OK);
    let listed = f.json_stdout(&proposals);
    assert_eq!(listed["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(listed["proposals"][0]["proposal_id"], proposal_id);

    // Fail-before control: without these subcommands the run would exit 2.
    let missing = f.run(&["read", "missing.md"]);
    assert_exit(&missing, EXIT_NOT_FOUND);
    let err = f.json_stdout(&missing);
    assert_eq!(err["error"], "not_found");
}

#[test]
fn write_forbidden_and_conflict_use_distinct_exit_codes() {
    let f = Fixture::new();
    let read = f.run(&["read", "notes/alpha.md"]);
    let rev = f.json_stdout(&read)["revision"]
        .as_str()
        .unwrap()
        .to_string();

    let forbidden = f.run(&[
        "write",
        "--path",
        "notes/alpha.md",
        "--expected-revision",
        &rev,
        "--content-base64",
        &STANDARD.encode(b"nope"),
        "--operation-id",
        "cli-write-forbidden",
    ]);
    assert_exit(&forbidden, EXIT_FORBIDDEN);
    assert_eq!(f.json_stdout(&forbidden)["error"], "forbidden");

    let store =
        okilum_core::agent_write::AgentWriteStore::open(&f.vault, Some(f.state.path())).unwrap();
    store.add_allowed_folder("notes").unwrap();

    let stale = f.run(&[
        "write",
        "--path",
        "notes/alpha.md",
        "--expected-revision",
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        "--content-base64",
        &STANDARD.encode(b"stale"),
        "--operation-id",
        "cli-write-stale",
    ]);
    assert_exit(&stale, EXIT_CONFLICT);
    let stale_json = f.json_stdout(&stale);
    assert_eq!(stale_json["error"], "conflict");
    assert_eq!(stale_json["current_revision"], rev);
}

#[test]
fn skill_install_writes_embedded_skill_to_dest() {
    let dest = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_okilum-cored"))
        .args(["skill", "install", "--dest", dest.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_exit(&out, EXIT_OK);
    let body = fs::read_to_string(dest.path().join("okilum/SKILL.md")).unwrap();
    assert!(body.contains("read_source") || body.contains("revision"));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert!(json["installed"].as_str().unwrap().contains("SKILL.md"));
}
